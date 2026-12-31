//! 批写校验、事务编排与回执。
use super::*;
// 编号请求缓存完整回执，重放时恢复相同的批次标识与恢复顺序。
#[derive(Clone, prost::Message)]
struct BatchReceipt {
    #[prost(message, required, tag = "1")]
    result: proto::BatchWriteResult,
    #[prost(string, tag = "2")]
    transaction: String,
    #[prost(bytes, tag = "3")]
    recovery: Vec<u8>,
    #[prost(uint64, optional, tag = "4")]
    readback_us: Option<u64>,
    #[prost(string, repeated, tag = "5")]
    public_unrestored: Vec<String>,
    // 仅缓存已脱敏的故障，重放使用首次处理时的语义。
    #[prost(bytes, tag = "6")]
    failure_diagnostic: Vec<u8>,
}

pub(super) fn public_unrestored_items(
    entries: &[String],
    inputs: &[(Variable, Vec<u8>)],
) -> Vec<String> {
    let prefixes = inputs
        .iter()
        .map(|(target, _)| format!("{} @ {}", target.symbol(), target.address()))
        .collect::<Vec<_>>();
    entries
        .iter()
        .map(|entry| {
            prefixes
                .iter()
                .find(|prefix| {
                    entry.as_str() == prefix.as_str()
                        || entry
                            .strip_prefix(prefix.as_str())
                            .is_some_and(|rest| rest.starts_with(": "))
                })
                .map_or_else(
                    || "未报告可公开的未恢复项".to_owned(),
                    |prefix| {
                        let mut public = prefix.clone();
                        if public.len() > 160 {
                            public.truncate(public.floor_char_boundary(160));
                            public.push('…');
                        }
                        public
                    },
                )
        })
        .collect()
}

pub(super) fn batch_execution_diagnostic(fault: Option<&Fault>, restored: bool) -> Diagnostic {
    let diagnostic = fault.map_or_else(
        || {
            Diagnostic::new(
                SESSION_WRITE_PREFLIGHT_CODE,
                Severity::Error,
                "批次预检未通过",
            )
            .with_target(Target::session("write_batch"))
        },
        |fault| wire_diagnostic(&public_fault(fault)),
    );
    if !restored {
        return diagnostic
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_retry(RetryCondition::manual(
                "未下发设备写入，重新核对原值和输入后再审批",
            ));
    }
    let state = if diagnostic.code() == XCP_TIMEOUT_CODE {
        ExecutionState::Unknown
    } else {
        ExecutionState::Failed
    };
    diagnostic
        .with_execution(state)
        .with_recovery(RecoveryState::Completed)
        .with_suggestion("已核对原值，检查批次审计和设备当前状态")
        .with_retry(RetryCondition::manual("重新读取并人工核对，禁止自动重试"))
}

pub(super) fn batch_failure_diagnostic(
    result: &proto::BatchWriteResult,
    transaction: &str,
    public_unrestored: &[String],
) -> Option<Diagnostic> {
    if result.committed || result.unrestored.is_empty() || public_unrestored.is_empty() {
        return None;
    }
    let transaction = if !transaction.is_empty()
        && transaction.len() <= 96
        && transaction
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        transaction
    } else {
        "write_batch"
    };
    let unrestored = public_unrestored.to_vec();
    let mut diagnostic = Diagnostic::rollback_failed(
        SESSION_RESTORE_CODE,
        Severity::Error,
        "批量写入失败，回滚未完成",
        Some(Target::session(transaction)),
        unrestored,
        std::iter::empty::<openape_diag::Cause>(),
    );
    if transaction != "write_batch" {
        diagnostic =
            diagnostic.with_detail(DetailLevel::Summary, "batch_no", || transaction.to_owned());
    }
    Some(diagnostic)
}

pub(super) fn attach_batch_failure_diagnostic(
    response: &mut Response<proto::BatchWriteResult>,
    transaction: &str,
    public_unrestored: &[String],
) {
    if let Some(diagnostic) =
        batch_failure_diagnostic(response.get_ref(), transaction, public_unrestored)
    {
        insert_encoded_diagnostic(response.metadata_mut(), &encode_diagnostic(&diagnostic));
    }
}

#[tonic::async_trait]
impl proto::checked_calibration_server::CheckedCalibration for OpenApeService {
    async fn write_batch(
        &self,
        request: Request<proto::CheckedBatch>,
    ) -> Result<Response<proto::BatchWriteResult>, Status> {
        use proto::script_runtime_server::ScriptRuntime;
        let (metadata, extensions, mut check) = request.into_parts();
        if metadata.contains_key("x-openape-request-id") {
            return Err(Status::invalid_argument("核对式批写不接受重放编号"));
        }
        let writes = std::mem::take(&mut check.writes);
        if writes.is_empty()
            || writes.len() > 64
            || check.originals.len() != writes.len()
            || writes.iter().zip(&check.originals).any(|(w, b)| {
                w.symbol.trim().is_empty()
                    || w.value.is_some()
                    || !(1..=32).contains(&b.len())
                    || w.len as usize != b.len()
            })
        {
            return Err(Status::invalid_argument("缺少标定目标或原始字节"));
        }
        if let Some(trial) = check.trial.take() {
            let [w] = writes.as_slice() else {
                return Err(Status::invalid_argument("脚本意图必须是单项"));
            };
            if trial.operation != "trial" {
                return Err(Status::invalid_argument("仅允许隔离试运行"));
            }
            let address = u64::from(parse_address(&w.address)?.get());
            let data = parse_hex_bytes(&w.data_hex)?;
            let expected = openape_script::cache::sha256_hex(
                &[address.to_be_bytes().as_slice(), data.as_slice()].concat(),
            );
            let receipt = self
                .change(Request::from_parts(
                    metadata.clone(),
                    Default::default(),
                    trial,
                ))
                .await?
                .into_inner();
            if receipt.trial_intents != 1 || receipt.trial_intent_digest != expected {
                return Err(Status::aborted("脚本单拍输出与批准的唯一写意图不符"));
            }
        }
        let mut checked =
            Request::from_parts(metadata, extensions, proto::BatchWriteRequest { writes });
        checked.extensions_mut().insert(check);
        proto::calibration_server::Calibration::write_batch(self, checked).await
    }
}

#[tonic::async_trait]
impl proto::calibration_server::Calibration for OpenApeService {
    async fn write_batch(
        &self,
        request: Request<proto::BatchWriteRequest>,
    ) -> Result<Response<proto::BatchWriteResult>, Status> {
        let receipt = self
            .state
            .interaction
            .once("write_batch", request, |request| async move {
                let token = crate::lease::token(&request)?;
                let state = self.state.clone();
                let reference = request
                    .metadata()
                    .get(proto::CORRELATION_HEADER)
                    .map(|v| {
                        v.to_str()
                            .ok()
                            .filter(|s| {
                                !s.is_empty()
                                    && s.len() <= 48
                                    && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                            })
                            .map(str::to_owned)
                            .ok_or_else(|| Status::invalid_argument("批次核查码无效"))
                    })
                    .transpose()
                    .map_err(write_preflight_rejected)?;
                let permit = request
                    .extensions()
                    .get::<Arc<crate::interaction::Permit>>()
                    .cloned();
                let checked = request.extensions().get::<proto::CheckedBatch>().cloned();
                let reqs = request.into_inner().writes;
                if reqs.is_empty() || reqs.len() > 256 {
                    return Err(write_preflight_rejected(Status::invalid_argument(
                        "批次须包含 1 至 256 项",
                    )));
                }
                let service = self.clone();
                let trace = crate::history::current();
                tokio::spawn(async move {
                    let _config = if checked.is_some() {
                        Some(state.config.read().await)
                    } else {
                        None
                    };
                    if let Some(check) = &checked
                        && (check.instance != state.sources.instance().to_string()
                            || check.revision != state.config_tx.lock().await.gate.revision().get())
                    {
                        return Err(Status::aborted("配置或实例已变化"));
                    }
                    let link = state.link().await;
                    let active = state.project.read().await;
                    if active.as_ref().is_some_and(|p| !p.valid) {
                        return Err(write_preflight_rejected(Status::failed_precondition(
                            "工程校验失败",
                        )));
                    }
                    let tree = active
                        .as_ref()
                        .and_then(|p| p.tree.as_ref())
                        .or_else(|| state.tree().map(Arc::as_ref));
                    let context = state.write_context().ok_or_else(|| {
                        write_preflight_rejected(Status::failed_precondition("没有审计上下文"))
                    })?;
                    let semantic = active.as_ref().and_then(|p| p.a2l_tree.as_ref());
                    let inputs = batch_inputs(tree, semantic, reqs)?;
                    let mut guard = link.exclusive().await?;
                    let (_lease, actor) = service.authorize(token).await?;
                    if let Some(check) = &checked {
                        if check.epoch != link.events().metadata().epoch().get()
                            || check.mode != mode_label(context.mode())
                        {
                            return Err(Status::aborted("连接代次或工程模式已变化"));
                        }
                        for ((variable, value), expected) in inputs.iter().zip(&check.originals) {
                            let len = variable
                                .byte_len()
                                .ok_or_else(|| Status::invalid_argument("原值长度无效"))?;
                            if variable.role() == Some(openape_cal_core::Role::Measurement)
                                || usize::from(len.get()) != expected.len()
                                || expected == value
                            {
                                return Err(Status::invalid_argument("只读、未变化或目标长度不符"));
                            }
                            if guard
                                .read(variable.address(), len)
                                .await
                                .map_err(to_status)?
                                != *expected
                            {
                                return Err(Status::aborted("标定原值已变化"));
                            }
                        }
                    }
                    let mut context = context.with_actor(actor);
                    let journal = state.write_journal().cloned();
                    let tx_id = if let Some(journal) = &journal {
                        let items = inputs
                            .iter()
                            .map(|(target, value)| crate::write_tx::ItemIntent {
                                symbol: target.symbol().to_string(),
                                address: target.address().get(),
                                len: value.len(),
                            })
                            .collect();
                        Some(
                            journal
                                .begin(context.actor(), context.mode(), items, reference.as_deref())
                                .map_err(to_status)?,
                        )
                    } else {
                        None
                    };
                    if let Some(id) = &tx_id {
                        context.tag_transaction(id).map_err(to_status)?;
                    }
                    if let Some(permit) = &permit
                        && let Err(status) =
                            permit.begin_batch(&state.interaction, tx_id.as_deref())
                    {
                        if let (Some(journal), Some(id)) = (&journal, tx_id.as_deref()) {
                            journal
                                .finish(id, false, "接管中，批次未下发", &[])
                                .map_err(to_status)?;
                        }
                        return Err(status);
                    }
                    if let Some(trace) = &trace {
                        trace.batch(tx_id.as_deref(), inputs.len());
                    }
                    let mut recovered = Vec::new();
                    let mut first_fault = None;
                    let result = guard
                        .write_batch_with_originals(
                            &inputs,
                            &context,
                            &mut recovered,
                            checked.as_ref().map(|check| check.originals.as_slice()),
                            &mut first_fault,
                        )
                        .await;
                    if let Some(trace) = &trace {
                        match &result {
                            Ok((items, _)) => trace.step(
                                "readback",
                                format!(
                                    "items={} changed={} audited",
                                    items.len(),
                                    items.iter().filter(|x| x.before != x.after).count()
                                ),
                            ),
                            Err(e) => trace.batch_failed(
                                recovered.len(),
                                e.unrestored.len(),
                                first_fault.as_ref().map(|f| f.code().to_string()),
                            ),
                        }
                    }
                    let public_unrestored = match &result {
                        Err(err) => public_unrestored_items(&err.unrestored, &inputs),
                        Ok(_) => Vec::new(),
                    };
                    if let (Some(journal), Some(tx_id)) = (&journal, tx_id.as_deref()) {
                        let (committed, failure, unrestored) = match &result {
                            Ok(_) => (true, String::new(), Vec::new()),
                            Err(err) => (false, err.failure.clone(), err.unrestored.clone()),
                        };
                        if let Err(err) = journal.finish(tx_id, committed, &failure, &unrestored) {
                            state.interaction.quarantine_batch(tx_id);
                            tracing::error!(
                                tx_id,
                                %err,
                                "标定写事务结果未落盘，重启后将按未闭合核查"
                            );
                            return Err(Status::data_loss(format!(
                                "批次 {tx_id} 结果未落盘，请核查设备与审计，禁止重试"
                            )));
                        }
                    }
                    if let Some(permit) = &permit {
                        permit.finish_batch(
                            result.is_ok(),
                            result.as_ref().is_err_and(|e| !e.unrestored.is_empty()),
                        );
                    }
                    let readback_us = result
                        .as_ref()
                        .ok()
                        .and_then(|(_, at)| link.capture.as_ref()?.stream().time_us_at(*at));
                    let response = match result {
                        Ok((items, _)) => proto::BatchWriteResult {
                            committed: true,
                            written: items
                                .into_iter()
                                .map(|item| write_response(&link, item))
                                .collect(),
                            ..Default::default()
                        },
                        Err(err) => proto::BatchWriteResult {
                            failure: if contains_private_text(&err.failure) {
                                "批量写入失败，非公开详情已省略，请核对审计".into()
                            } else {
                                err.failure
                            },
                            unrestored: public_unrestored.clone(),
                            ..Default::default()
                        },
                    };
                    let failure_diagnostic = if !response.committed && public_unrestored.is_empty()
                    {
                        serde_json::to_vec(&batch_execution_diagnostic(
                            first_fault.as_ref(),
                            !recovered.is_empty(),
                        ))
                        .map_err(|_| Status::internal("批次诊断编码失败，请核对审计"))?
                    } else {
                        Vec::new()
                    };
                    let mut recovery = Vec::with_capacity(recovered.len() * 2);
                    for (index, rewritten) in recovered {
                        recovery.push(
                            u8::try_from(index).map_err(|_| Status::internal("恢复下标越界"))?,
                        );
                        recovery.push(u8::from(rewritten));
                    }
                    Ok(Response::new(BatchReceipt {
                        result: response,
                        transaction: tx_id.unwrap_or_default(),
                        readback_us,
                        recovery,
                        public_unrestored,
                        failure_diagnostic,
                    }))
                })
                .await
                .map_err(|_| Status::internal("批次任务异常，请核对 ECU 与审计记录"))?
            })
            .await?
            .into_inner();
        if let Some(trace) = crate::history::current() {
            trace.batch_output(
                &receipt.transaction,
                receipt.result.committed,
                receipt.result.written.len(),
                receipt.recovery.len() / 2,
                receipt.public_unrestored.len(),
            );
        }
        let mut response = Response::new(receipt.result);
        if let Some(at) = receipt.readback_us {
            response
                .metadata_mut()
                .insert(proto::READBACK_US_HEADER, at.into());
        }
        if !receipt.transaction.is_empty() {
            response.metadata_mut().insert(
                proto::TRANSACTION_HEADER,
                receipt
                    .transaction
                    .parse()
                    .map_err(|_| Status::internal("批次标识无效，请核对审计"))?,
            );
        }
        if !receipt.recovery.is_empty() {
            response.metadata_mut().insert_bin(
                proto::RECOVERY_HEADER,
                tonic::metadata::MetadataValue::from_bytes(&receipt.recovery),
            );
        }
        if !receipt.failure_diagnostic.is_empty() {
            let mut diagnostic: Diagnostic = serde_json::from_slice(&receipt.failure_diagnostic)
                .map_err(|_| Status::internal("批次诊断解码失败，请核对审计"))?;
            if !receipt.transaction.is_empty() {
                diagnostic = diagnostic.with_detail(DetailLevel::Summary, "batch_no", || {
                    receipt.transaction.clone()
                });
            }
            insert_encoded_diagnostic(response.metadata_mut(), &encode_diagnostic(&diagnostic));
        }
        attach_batch_failure_diagnostic(
            &mut response,
            &receipt.transaction,
            &receipt.public_unrestored,
        );
        Ok(response)
    }
}

fn batch_inputs(
    tree: Option<&VariableTree>,
    semantic: Option<&VariableTree>,
    reqs: Vec<proto::WriteRequest>,
) -> Result<Vec<(Variable, Vec<u8>)>, Status> {
    let mut inputs = Vec::new();
    for req in reqs {
        let address = parse_address(&req.address).map_err(write_preflight_rejected)?;
        // 双来源时保留主工程的身份校验，再使用 A2L 的角色和量程复核整批。

        let selected = if let Some(symbol) = Symbol::new(req.symbol.trim())
            && let Some(var) = semantic.and_then(|t| t.get(&symbol))
        {
            let primary = tree.and_then(|t| t.get(&symbol)).ok_or_else(|| {
                write_preflight_rejected(Status::invalid_argument("主工程缺少目标"))
            })?;
            if var.address() != primary.address()
                || var.elem() != primary.elem()
                || var.byte_len() != primary.byte_len()
                || var.byte_order() != primary.byte_order()
            {
                return Err(write_preflight_rejected(Status::failed_precondition(
                    "标定目标布局冲突",
                )));
            }
            semantic
        } else {
            tree
        };
        let (target, data) = resolve_target(selected, &req.symbol, address, &req)
            .map_err(write_preflight_rejected)?;
        if address != target.address() || (req.len != 0 && req.len as usize != data.len()) {
            return Err(write_preflight_rejected(Status::invalid_argument(
                "地址或长度与目标不一致",
            )));
        }
        inputs.push((target, data));
    }
    Ok(inputs)
}
