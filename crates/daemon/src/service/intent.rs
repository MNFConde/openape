//! 脚本事务执行与结果分类。
use super::*;
impl OpenApeService {
    /// 执行脚本发来的事务意图（M9-03.04）。
    ///
    /// 这是脚本意图变成设备写入的**唯一**入口，四道复核按顺序落在这里：
    ///
    /// 1. **代次**：`generation` 必须等于配置事务守卫的当前代次，否则拒（旧代次的
    ///    意图不该落到新配置上）；
    /// 2. **写权**：复用既有 `WriteLeaseBook`——令牌无效、过期、被别人接管一律拒，
    ///    拒绝时**零设备调用**；
    /// 3. **工程与地址范围**：工程校验失败、没有变量树、地址上没有长度匹配的
    ///    可写目标，一律拒——明确标成观测量的只读量不能当写目标；
    /// 4. **设备侧执行**：走既有 `tx::Exclusive` 与 `Session::write_one`，快照、
    ///    读回与审计仍由那条路径写，脚本侧不另开一条写路径。
    ///
    /// 失败分类只有两种：能证明没碰设备的算拒收（`Rejected`），其余一律按未确认
    /// 处理（`Unconfirmed`）——脚本重启也不重放。M9-04 的交互租约复核加在本函数
    /// 的写权那一步，不另建绕行路径。
    pub(crate) async fn execute_script_intent(
        &self,
        token: Option<&openape_session::LeaseToken>,
        generation: u64,
        expected_epoch: u64,
        intent: &openape_script::TxIntent,
    ) -> crate::script::IntentOutcome {
        crate::history::script(
            self.state.history.as_ref(),
            generation,
            intent.id,
            intent.data.len(),
            self.apply_intent(token, generation, expected_epoch, intent),
        )
        .await
    }

    async fn apply_intent(
        &self,
        token: Option<&openape_session::LeaseToken>,
        generation: u64,
        expected_epoch: u64,
        intent: &openape_script::TxIntent,
    ) -> crate::script::IntentOutcome {
        use crate::script::IntentOutcome;
        let reject = |code: &'static str, detail: String| IntentOutcome::Rejected { code, detail };

        // 1. 代次复核。
        let _interaction = match self.state.interaction.script_permit().await {
            Ok(value) => value,
            Err(err) => return reject("interaction_locked", err.message().to_owned()),
        };
        let _config = self.state.config.read().await;
        let revision = self.state.config_tx.lock().await.gate.revision().get();
        if revision != generation {
            return reject(
                "stale_generation",
                format!("意图基于代次 {generation}，当前代次是 {revision}"),
            );
        }
        // 2. 写权复核（复用既有租约簿）。
        let Some(token) = token else {
            return reject(
                "lease_required",
                "脚本没有写权令牌：意图只在持写权的会话下执行".to_owned(),
            );
        };
        let link = self.state.link().await;
        if link.events().metadata().epoch().get() != expected_epoch {
            return reject(
                "stale_epoch",
                "脚本意图来自已结束的连接，必须重新采集".to_owned(),
            );
        }
        // 3. 工程与地址范围。
        let active = self.state.project.read().await;
        if active.as_ref().is_some_and(|project| !project.valid) {
            return reject(
                "project_invalid",
                "工程校验失败，请先修正描述文件".to_owned(),
            );
        }
        let tree = active
            .as_ref()
            .and_then(|project| project.tree.as_ref())
            .or_else(|| self.state.tree().map(Arc::as_ref));
        let Some(tree) = tree else {
            return reject(
                "no_project",
                "没有变量清单，意图地址无从校验：启动 daemon 时给 --elf 或 --a2l".to_owned(),
            );
        };
        let wanted = intent.data.len();
        let target = tree.iter().find(|variable| {
            variable.address().get() as u64 == intent.address
                && variable.byte_len().map(|len| len.get() as usize) == Some(wanted)
                // 明确标成只读观测量的一律不当写目标；仅 ELF 档没有角色语义
                // （`role() == None`），沿用既有 `WriteMemory` 的按地址口径。
                && variable.role() != Some(openape_cal_core::Role::Measurement)
        });
        let Some(target) = target else {
            return reject(
                "address_out_of_range",
                format!(
                    "地址 {:#x} 上没有长度 {wanted} 的可写特征量",
                    intent.address
                ),
            );
        };
        let semantic = active.as_ref().and_then(|p| p.a2l_tree.as_ref());
        let target = match target::effective_target(target, semantic) {
            Ok(target) if target.role() != Some(openape_cal_core::Role::Measurement) => target,
            _ => return reject("address_out_of_range", "脚本目标只读或描述文件冲突".into()),
        };
        let Some(context) = self.state.write_context().cloned() else {
            return reject(
                "no_write_context",
                "daemon 没有写入上下文（未加载描述文件也没给 --state-dir）".to_owned(),
            );
        };
        // 4. 设备侧执行：独占事务 + 既有写入口（快照、读回、审计都在里面）。
        let mut guard = match link.exclusive().await {
            Ok(guard) => guard,
            Err(status) => return reject("busy", status.message().to_owned()),
        };
        let lease = match self.authorize(token.clone()).await {
            Ok(authorized) => authorized,
            Err(status) => return reject("permission_denied", status.message().to_owned()),
        };
        crate::history::step("authorized", "interaction + lease");
        crate::history::step("execute", "write_one");
        match lease
            .write_one(
                &self.state.interaction,
                &mut guard,
                target,
                &intent.data,
                &context,
                "script_intent",
            )
            .await
        {
            Ok(written) => IntentOutcome::Executed {
                symbol: written.symbol.to_string(),
                address: written.address.get() as u64,
                bytes: written.after.len(),
            },
            Err(fault) => classify_intent_fault(fault),
        }
    }
}

/// 意图执行失败的分类。
///
/// 只有能**证明**没碰设备的失败才当拒收：快照落盘失败、写入长度不符、量程越界
/// 都发生在下发之前。其余（设备无应答、读回不符、审计落盘失败、任何传输层错误）
/// 一律按未确认——设备可能已经改了，重放会把值改回去。
fn classify_intent_fault(fault: openape_diag::Fault) -> crate::script::IntentOutcome {
    use openape_diag::Domain;
    use openape_session::seq as session_seq;
    let code = fault.code();
    let before_device = code.domain() == Domain::Session
        && matches!(
            code.get().saturating_sub(Domain::Session.code_base()),
            session_seq::SNAPSHOT
                | session_seq::WRITE_LEN
                | session_seq::RANGE
                | session_seq::LEASE_EXPIRED
        );
    let detail = fault.to_string();
    if before_device {
        crate::script::IntentOutcome::Rejected {
            code: "pre_device_failure",
            detail,
        }
    } else {
        crate::script::IntentOutcome::Unconfirmed { detail }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::IntentOutcome;
    use openape_session::seq;

    #[test]
    fn outcome_depends_on_dispatch_stage_even_with_identical_text() {
        let classify = |code| {
            classify_intent_fault(Fault::new(
                FaultCode::from_const(Domain::Session, code),
                Severity::Error,
                "同一条提示",
            ))
        };
        assert!(matches!(
            classify(seq::LEASE_EXPIRED),
            IntentOutcome::Rejected { .. }
        ));
        assert!(matches!(
            classify(seq::WRITE_LEN),
            IntentOutcome::Rejected { .. }
        ));
        assert!(matches!(
            classify_intent_fault(Fault::new(
                FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY),
                Severity::Error,
                "同一条提示"
            )),
            IntentOutcome::Unconfirmed { .. }
        ));
        assert!(matches!(
            classify(seq::AUDIT),
            IntentOutcome::Unconfirmed { .. }
        ));
    }
}
