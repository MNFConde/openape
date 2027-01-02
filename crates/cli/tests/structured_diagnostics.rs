//! CLI 侧共享诊断回归：四类常见失败经过 RPC 摘要与载荷后保持同一语义。
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;

use openape_diag::{
    Diagnostic, DiagnosticValue, Domain, ExecutionState, FaultCode, RecoveryState, Severity, Target,
};

fn code(sequence: u32) -> FaultCode {
    FaultCode::new(Domain::Session, sequence).expect("诊断序号合法")
}

#[test]
fn cli_rpc_diagnostics_preserve_range_lease_timeout_and_rollback_semantics() {
    let diagnostics = [
        Diagnostic::out_of_range(
            code(15),
            Severity::Error,
            "标定值越界",
            Target::variable("gain").with_field("values[2]"),
            DiagnosticValue::range(0.0, 100.0),
            DiagnosticValue::Number(125.0),
        ),
        Diagnostic::lease_expired(
            code(21),
            Severity::Error,
            "写权租约已过期",
            Target::session("write-lease"),
            "lease_expired",
        ),
        Diagnostic::timeout(
            FaultCode::from_const(Domain::Xcp, 1),
            Severity::Error,
            "写入结果未确认",
            Some(Target::session("batch-8")),
            "等待写入回执超时",
        ),
        Diagnostic::rollback_failed(
            code(13),
            Severity::Error,
            "批量写入后回滚失败",
            Some(Target::session("batch-9")),
            ["gain", "offset"],
            [],
        ),
    ];

    let expected = [
        (
            ExecutionState::Rejected,
            RecoveryState::NotRequired,
            "after_condition",
        ),
        (
            ExecutionState::Rejected,
            RecoveryState::NotRequired,
            "after_condition",
        ),
        (
            ExecutionState::Unknown,
            RecoveryState::Unknown,
            "after_verification",
        ),
        (ExecutionState::Partial, RecoveryState::Failed, "manual"),
    ];

    for (diagnostic, (execution, recovery, retry)) in diagnostics.iter().zip(expected) {
        let encoded = openape_diag::encode_diagnostic(diagnostic);
        let summary: BTreeMap<_, _> = encoded.headers().into_iter().collect();
        let decoded =
            openape_diag::decode_diagnostic(diagnostic.message(), encoded.payload(), |key| {
                summary.get(key).copied()
            })
            .expect("CLI 接收的摘要和载荷应能一致解码");

        assert_eq!(&decoded, diagnostic);
        assert_eq!(decoded.execution(), execution);
        assert_eq!(decoded.recovery(), recovery);
        assert_eq!(decoded.retry().kind(), retry);
        assert!(!decoded.auto_retry_allowed());

        let json = serde_json::to_value(&decoded).expect("诊断可输出为 CLI JSON");
        assert_eq!(json["execution"], execution.as_str());
        assert_eq!(json["recovery"], recovery.as_str());
        assert_eq!(json["retry"]["kind"], retry);
    }
}
