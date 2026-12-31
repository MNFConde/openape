//! 四类高频故障的共享诊断构造。
//!
//! 这里只复用 [`Diagnostic`] 及其既有字段，不另造错误结构。业务层负责给出稳定
//! 错误码、公开对象与具体消息；本模块集中固化执行状态、恢复状态、修复建议和
//! 重试条件，避免 GUI、CLI 与 MCP 各自推导出不同语义。

use crate::{
    Cause, DetailLevel, Diagnostic, DiagnosticValue, Domain, ExecutionState, FaultCode,
    RecoveryState, RetryCondition, Severity, Target,
};

impl Diagnostic {
    /// 只向协作端投影本次批准的批写符号、索引字段和数值诊断。
    /// 自由文本、任意详情与未批准符号均不进入结果。
    pub fn for_assisted_batch(&self, approved_symbols: &[&str]) -> Self {
        let approved_symbols = approved_symbols
            .iter()
            .copied()
            .filter(|symbol| safe_batch_symbol(symbol))
            .collect::<Vec<_>>();
        let code = self.code();
        let severity = self.severity();
        let approved_target = self.target().filter(|target| {
            target.kind() == crate::ObjectKind::Variable && approved_symbols.contains(&target.id())
        });
        let target = approved_target.map(|target| {
            let mut projected = Target::variable(target.id());
            if let Some(field) = target.field().filter(|field| safe_batch_field(field)) {
                projected = projected.with_field(field);
            }
            projected
        });
        let mut projected = if self.recovery() == RecoveryState::Failed
            && self.execution() == ExecutionState::Partial
        {
            let unrestored = self
                .detail("unrestored")
                .unwrap_or_default()
                .split(", ")
                .map(|entry| entry.split_once(" @ ").map_or(entry, |(symbol, _)| symbol))
                .filter(|symbol| approved_symbols.contains(symbol))
                .collect::<Vec<_>>();
            Self::rollback_failed(
                code,
                severity,
                "批量写入未完全恢复",
                target.clone(),
                unrestored,
                [],
            )
        } else if self.execution() == ExecutionState::Unknown {
            Self::timeout(
                code,
                severity,
                "批量写入结果未知",
                target.clone(),
                "未取得确定回执",
            )
        } else if code == FaultCode::from_const(Domain::Session, 21) {
            Self::lease_expired(
                code,
                severity,
                "写权已到期",
                Target::session("lease").with_field("token"),
                "lease_expired",
            )
        } else if code == FaultCode::from_const(Domain::Session, 15) && approved_target.is_some() {
            let target = target.unwrap_or_else(|| Target::session("approved_batch"));
            Self::out_of_range(
                code,
                severity,
                "批量标定值超出量程",
                target,
                public_numeric(self.expected()).unwrap_or_else(|| "对象定义的有效范围".into()),
                public_numeric(self.actual()).unwrap_or_else(|| "请在桌面核对".into()),
            )
        } else {
            Self::new(code, severity, "批量标定请求失败")
                .with_retry(RetryCondition::manual("请在桌面核对后重新批准"))
        }
        .with_execution(self.execution())
        .with_recovery(self.recovery());

        if self.detail("lease_release") == Some("unconfirmed") {
            projected = projected.with_unconfirmed_release();
        }
        if !approved_symbols.is_empty() {
            let listed = approved_symbols.join(", ");
            projected =
                projected.with_detail(DetailLevel::Summary, "approved_symbols", move || listed);
        }
        projected
    }

    /// 只向协作端投影已批准的标量和可公开的故障字段。
    /// 不复制驱动文本、地址、自由格式详情或核查凭据。
    pub fn for_assisted_scalar(&self, symbol: &str) -> Self {
        let target = Target::variable(symbol).with_field("values[0]");
        let code = self.code();
        let severity = self.severity();
        let projected = if self.recovery() == RecoveryState::Failed
            && self.execution() == ExecutionState::Partial
        {
            Self::rollback_failed(code, severity, "写入未完全恢复", Some(target), [symbol], [])
        } else if self.execution() == ExecutionState::Unknown {
            Self::timeout(
                code,
                severity,
                "写入结果未知",
                Some(target),
                "未取得确定回执",
            )
        } else if code == FaultCode::from_const(Domain::Session, 21) {
            Self::lease_expired(
                code,
                severity,
                "写权已到期",
                Target::session("lease").with_field("token"),
                "lease_expired",
            )
        } else if code == FaultCode::from_const(Domain::Session, 15) {
            Self::out_of_range(
                code,
                severity,
                "标量值超出量程",
                target,
                public_numeric(self.expected()).unwrap_or_else(|| "对象定义的有效范围".into()),
                public_numeric(self.actual()).unwrap_or_else(|| "请在桌面核对".into()),
            )
        } else {
            Self::new(code, severity, "标定请求失败")
                .with_target(target)
                .with_retry(RetryCondition::manual("请在桌面核对后重新批准"))
        };
        let projected = projected
            .with_execution(self.execution())
            .with_recovery(self.recovery())
            .with_causes(self.causes().iter().take(8).map(|item| {
                let cause = Cause::new("详情请在桌面核对");
                if let Some(code) = item.code() {
                    cause.with_code(code)
                } else {
                    cause
                }
            }));
        if self.detail("lease_release") == Some("unconfirmed") {
            projected.with_unconfirmed_release()
        } else {
            projected
        }
    }

    /// 写权清理异常不改变已经确定的主操作执行与恢复结论。
    pub fn with_unconfirmed_release(self) -> Self {
        self.with_detail(DetailLevel::Summary, "lease_release", || {
            "unconfirmed".to_owned()
        })
        .with_suggestion("释放写权未确认，请核对当前持有人和审计")
        .with_retry(RetryCondition::manual("先核查写权与原操作，禁止自动重试"))
    }

    /// 构造一次在产生副作用前被拒绝的越界诊断。
    ///
    /// `target` 应同时携带对象标识和字段位置，`expected` 与 `actual` 应分别描述
    /// 允许范围和本次实测值。调用方仍可继续追加具体修复建议。
    pub fn out_of_range(
        code: FaultCode,
        severity: Severity,
        message: impl Into<String>,
        target: Target,
        expected: DiagnosticValue,
        actual: DiagnosticValue,
    ) -> Self {
        Self::new(code, severity, message)
            .with_target(target)
            .with_expectation(expected, actual)
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_suggestion("按对象定义的有效范围修正值后重新提交")
            .with_retry(RetryCondition::after_condition(
                "将值调整到允许范围后重新提交",
            ))
    }

    /// 构造一次因写权租约到期而被拒绝的诊断。
    ///
    /// `actual` 用于说明服务端观察到的租约状态，例如 `lease_expired`。旧令牌
    /// 不会被本诊断恢复，重新取得写权是唯一的自动重试前置条件。
    pub fn lease_expired(
        code: FaultCode,
        severity: Severity,
        message: impl Into<String>,
        target: Target,
        actual: impl Into<DiagnosticValue>,
    ) -> Self {
        Self::new(code, severity, message)
            .with_target(target)
            .with_expectation("有效且未过期的写权租约", actual)
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_suggestion("重新申请写权租约；旧令牌不会自动恢复")
            .with_retry(RetryCondition::after_condition(
                "重新取得有效写权并核对设备状态后重试",
            ))
    }

    /// 构造一次已经发出操作但未收到确定回执的超时诊断。
    ///
    /// 该构造固定使用 [`ExecutionState::Unknown`] 和
    /// [`RecoveryState::Unknown`]，重试条件为
    /// [`RetryCondition::AfterVerification`]。即使调用方随后尝试覆盖为立即
    /// 重试，[`Diagnostic`] 的重试守卫仍会拒绝自动重试。尚未发出的请求超时不
    /// 应使用本构造。
    pub fn timeout(
        code: FaultCode,
        severity: Severity,
        message: impl Into<String>,
        target: Option<Target>,
        actual: impl Into<DiagnosticValue>,
    ) -> Self {
        let diagnostic = Self::new(code, severity, message)
            .with_expectation("在时限内收到可核对的执行回执", actual)
            .with_execution(ExecutionState::Unknown)
            .with_recovery(RecoveryState::Unknown)
            .with_suggestion("先读回核对设备实际状态并核对审计记录，禁止自动重试")
            .with_retry(RetryCondition::after_verification(
                "结果未知，先核对设备状态与审计记录",
            ));
        match target {
            Some(target) => diagnostic.with_target(target),
            None => diagnostic,
        }
    }

    /// 构造一次部分写入后回滚失败或仍有未恢复项的诊断。
    ///
    /// `unrestored` 中的条目会进入摘要档的 `unrestored` 详情，同时作为实测
    /// 值展示。恢复是否已经确认完成不由文本推断，诊断固定停在
    /// [`RecoveryState::Failed`]，并要求人工确认后才能处理。
    pub fn rollback_failed<U>(
        code: FaultCode,
        severity: Severity,
        message: impl Into<String>,
        target: Option<Target>,
        unrestored: impl IntoIterator<Item = U>,
        causes: impl IntoIterator<Item = Cause>,
    ) -> Self
    where
        U: Into<String>,
    {
        let unrestored = unrestored
            .into_iter()
            .map(Into::into)
            .collect::<Vec<String>>();
        let actual = if unrestored.is_empty() {
            DiagnosticValue::text("恢复失败且未报告可确认的未恢复项")
        } else {
            DiagnosticValue::text(unrestored.join(", "))
        };
        let mut diagnostic = Self::new(code, severity, message)
            .with_expectation("全部已写项恢复并完成读回核对", actual)
            .with_execution(ExecutionState::Partial)
            .with_recovery(RecoveryState::Failed)
            .with_causes(causes)
            .with_suggestion("暂停自动重试，逐项读回设备状态并按快照与审计人工核查")
            .with_retry(RetryCondition::manual(
                "回滚失败后必须人工确认恢复结果，禁止自动重试",
            ));
        if let Some(target) = target {
            diagnostic = diagnostic.with_target(target);
        }
        if !unrestored.is_empty() {
            let listed = unrestored.join(", ");
            diagnostic = diagnostic.with_detail(DetailLevel::Summary, "unrestored", move || listed);
        }
        diagnostic
    }
}

fn safe_batch_field(field: &str) -> bool {
    field.len() <= 64
        && field.starts_with("values[")
        && field.ends_with(']')
        && field[7..field.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
        && field.len() > 8
}

fn safe_batch_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 64
        && symbol
            .chars()
            .all(|character| character.is_alphanumeric() || "_.".contains(character))
}

fn public_numeric(value: Option<&DiagnosticValue>) -> Option<DiagnosticValue> {
    let value = value?;
    let valid = match value {
        DiagnosticValue::Integer(_) | DiagnosticValue::Unsigned(_) => true,
        DiagnosticValue::Number(n) => n.is_finite(),
        DiagnosticValue::Range { min, max } => min.is_finite() && max.is_finite(),
        DiagnosticValue::Text(s) if s.len() <= 96 => {
            let number = |v: &str| v.parse::<f64>().is_ok_and(f64::is_finite);
            number(s)
                || s.split_once("..=")
                    .is_some_and(|(a, b)| number(a) && number(b))
        }
        _ => false,
    };
    valid.then(|| value.clone())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn code(domain: Domain, sequence: u32) -> FaultCode {
        FaultCode::new(domain, sequence).expect("测试序号合法")
    }

    #[test]
    fn release_failure_preserves_primary_diagnosis() {
        let original = Diagnostic::rollback_failed(
            code(Domain::Session, 13),
            Severity::Error,
            "恢复失败",
            None,
            ["kp @ 0xDEAD"],
            [],
        );
        let view = original
            .clone()
            .with_unconfirmed_release()
            .for_assisted_scalar("kp");
        assert_eq!(view.code(), original.code());
        assert_eq!(view.execution(), ExecutionState::Partial);
        assert_eq!(view.recovery(), RecoveryState::Failed);
        assert_eq!(view.detail("lease_release"), Some("unconfirmed"));
        assert!(!view.auto_retry_allowed());
    }

    #[test]
    fn assisted_rollback_does_not_expose_addresses_or_private_causes() {
        let diagnostic = Diagnostic::rollback_failed(
            code(Domain::Session, 13),
            Severity::Error,
            "/tmp/private",
            None,
            ["cal_kp @ 0xdeadbeef"],
            [Cause::new("token=secret")],
        );
        let view = diagnostic.for_assisted_scalar("cal_kp");
        let wire = serde_json::to_string(&view).expect("诊断可序列化");
        assert!(
            !wire.contains("0xdeadbeef") && !wire.contains("secret") && !wire.contains("private")
        );
        assert_eq!(view.recovery(), RecoveryState::Failed);
        assert_eq!(view.execution(), ExecutionState::Partial);
        assert!(!view.auto_retry_allowed());
    }

    #[test]
    fn assisted_batch_keeps_approved_numeric_context_and_filters_private_data() {
        let diagnostic = Diagnostic::out_of_range(
            code(Domain::Session, 15),
            Severity::Error,
            "/private/path token=hidden 0xDEADBEEF",
            Target::variable("cal.limit")
                .with_field("values[1]")
                .with_source(crate::SourceLocation::new(9, 2, 0)),
            DiagnosticValue::range(0.0, 100.0),
            DiagnosticValue::Number(125.0),
        )
        .with_detail(DetailLevel::Summary, "check_code", || "secret-check".into())
        .with_detail(DetailLevel::Summary, "approved", || {
            "cal.limit,other".into()
        });
        let view = diagnostic.for_assisted_batch(&["cal.limit"]);
        let wire = serde_json::to_string(&view).expect("诊断可序列化");
        assert_eq!(view.target().map(Target::id), Some("cal.limit"));
        assert_eq!(view.target().and_then(Target::field), Some("values[1]"));
        assert_eq!(view.expected(), Some(&DiagnosticValue::range(0.0, 100.0)));
        assert_eq!(view.actual(), Some(&DiagnosticValue::Number(125.0)));
        assert_eq!(view.execution(), ExecutionState::Rejected);
        assert_eq!(view.recovery(), RecoveryState::NotRequired);
        assert_eq!(view.detail("approved_symbols"), Some("cal.limit"));
        assert!(wire.contains("cal.limit") && wire.contains("values[1]"));
        assert!(wire.contains("125.0") && wire.contains("100.0"));
        let unrelated = diagnostic.for_assisted_batch(&["cal.other"]);
        assert!(unrelated.actual().is_none() && unrelated.expected().is_none());
        for private in ["/private", "hidden", "DEADBEEF", "secret-check", "other"] {
            assert!(!wire.contains(private), "泄漏了 {private}");
        }
    }

    #[test]
    fn assisted_batch_rollback_lists_only_approved_symbols() {
        let diagnostic = Diagnostic::rollback_failed(
            code(Domain::Session, 13),
            Severity::Error,
            "private rollback detail",
            Some(Target::variable("cal.limit").with_field("/tmp/token")),
            ["cal.limit @ 0x0000DEAD", "not-approved", "0xDEAD"],
            [Cause::new("private cause")],
        );
        let view = diagnostic.for_assisted_batch(&["cal.limit", "cal.other"]);
        let wire = serde_json::to_string(&view).expect("诊断可序列化");
        assert_eq!(view.target().map(Target::id), Some("cal.limit"));
        assert_eq!(view.target().and_then(Target::field), None);
        assert_eq!(view.detail("unrestored"), Some("cal.limit"));
        assert_eq!(view.execution(), ExecutionState::Partial);
        assert_eq!(view.recovery(), RecoveryState::Failed);
        assert!(!wire.contains("not-approved"));
        for private in ["private", "0xDEAD", "/tmp", "token"] {
            assert!(!wire.contains(private), "泄漏了 {private}");
        }
    }

    #[test]
    fn out_of_range_sets_rejected_state_and_expectation() {
        let diagnostic = Diagnostic::out_of_range(
            code(Domain::Session, 15),
            Severity::Error,
            "写入值超出量程",
            Target::variable("engine.speed_limit").with_field("map[2][3]"),
            DiagnosticValue::range(0.0, 100.0),
            DiagnosticValue::Number(150.0),
        );

        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(
            diagnostic.target().map(Target::field),
            Some(Some("map[2][3]"))
        );

        let value = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(value["code"], 4015);
        assert_eq!(value["expected"]["kind"], "range");
        assert_eq!(value["actual"]["value"], 150.0);
        assert_eq!(value["execution"], "rejected");
        assert_eq!(value["recovery"], "not_required");
    }

    #[test]
    fn lease_expiry_sets_reacquire_condition() {
        let diagnostic = Diagnostic::lease_expired(
            code(Domain::Session, 21),
            Severity::Error,
            "写权租约已超时",
            Target::session("lease").with_field("token"),
            "lease_expired",
        );

        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
        let value = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(value["code"], 4021);
        assert_eq!(value["target"]["kind"], "session");
        assert_eq!(value["target"]["field"], "token");
        assert_eq!(value["actual"]["value"], "lease_expired");
    }

    #[test]
    fn timeout_keeps_unknown_result_closed_even_with_retry_override() {
        let diagnostic = Diagnostic::timeout(
            code(Domain::Xcp, 1),
            Severity::Error,
            "写入响应超时，结果未确认",
            Some(Target::variable("engine.speed_limit")),
            200.0_f64,
        )
        .with_retry(RetryCondition::immediate());

        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert_eq!(diagnostic.recovery(), RecoveryState::Unknown);
        assert_eq!(diagnostic.retry().kind(), "after_verification");
        assert!(!diagnostic.auto_retry_allowed());
        let value = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(value["code"], 2001);
        assert_eq!(value["execution"], "unknown");
        assert_eq!(value["recovery"], "unknown");
        assert_eq!(value["retry"]["kind"], "after_verification");
    }

    #[test]
    fn rollback_failure_keeps_unrestored_items_and_manual_recovery() {
        let diagnostic = Diagnostic::rollback_failed(
            code(Domain::Session, 13),
            Severity::Error,
            "批量写入失败，回滚未完成",
            Some(Target::session("batch-7")),
            ["engine.speed_limit", "engine.limit"],
            [Cause::new("回滚后读回不符").with_code(code(Domain::Session, 13))],
        );

        assert_eq!(diagnostic.execution(), ExecutionState::Partial);
        assert_eq!(diagnostic.recovery(), RecoveryState::Failed);
        assert_eq!(diagnostic.retry().kind(), "manual");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(
            diagnostic.detail("unrestored"),
            Some("engine.speed_limit, engine.limit")
        );
        let value = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(
            value["details"]["unrestored"],
            json!("engine.speed_limit, engine.limit")
        );
    }
}
