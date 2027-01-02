mod numeric_boundaries;

use super::*;
use openape_diag::{ExecutionState, RecoveryState};

#[test]
fn direct_write_preserves_range_and_timeout_states_in_both_formats() {
    let range = Fault::new(
        FaultCode::from_const(Domain::Session, 15),
        Severity::Error,
        "越界",
    )
    .with_context("symbol", "gain")
    .with_context("field", "values[0]")
    .with_context("expected", "0..=1")
    .with_context("actual", "2");
    let timeout = Fault::new(
        FaultCode::from_const(Domain::Xcp, 1),
        Severity::Error,
        "写入超时",
    )
    .with_context("command", "DOWNLOAD");
    for (fault, execution, recovery, retry, field) in [
        (
            range,
            ExecutionState::Rejected,
            RecoveryState::NotRequired,
            "after_condition",
            "values[0]",
        ),
        (
            timeout,
            ExecutionState::Unknown,
            RecoveryState::Unknown,
            "after_verification",
            "DOWNLOAD",
        ),
    ] {
        let mapped = direct_write_fault(fault);
        let diagnostic: Diagnostic =
            serde_json::from_str(&crate::output::render_fault(&mapped, true)).expect("JSON");
        assert_eq!(
            crate::output::render_fault(&mapped, false),
            diagnostic.to_string()
        );
        assert_eq!(diagnostic.execution(), execution);
        assert_eq!(diagnostic.recovery(), recovery);
        assert_eq!(diagnostic.retry().kind(), retry);
        assert_eq!(diagnostic.target().and_then(Target::field), Some(field));
        assert!(diagnostic.expected().is_some() && diagnostic.actual().is_some());
        assert!(!diagnostic.auto_retry_allowed());
    }
}

#[test]
fn invalid_local_field_is_rejected_with_target_and_expectations() {
    let variable = raw_variable(0x1000, 2).expect("目标");
    let fault = invalid_field(&variable, "len", "2".into(), "1".into(), "长度不符".into());
    let diagnostic = crate::lease::carried_diagnostic(&fault).expect("诊断");
    assert_eq!(diagnostic.target().and_then(Target::field), Some("len"));
    assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
    assert_eq!(
        diagnostic.expected().map(ToString::to_string).as_deref(),
        Some("2")
    );
    assert_eq!(
        diagnostic.actual().map(ToString::to_string).as_deref(),
        Some("1")
    );
    assert!(!diagnostic.auto_retry_allowed());
}

#[test]
fn invalid_batch_is_rejected_before_any_lease_request() {
    for items in [
        vec![],
        vec!["gain=1"],
        vec!["gain@0x10=NaN"],
        vec!["gain@0x10=inf"],
        vec!["gain@0x10=1", "gain@0x20=2"],
        vec!["gain@0x10=1", "bias@16=2"],
        vec!["gain@0x10=1"; 257],
    ] {
        let items = items.into_iter().map(str::to_owned).collect::<Vec<_>>();
        assert!(batch_request("operator", &items).is_err());
    }
}

#[test]
fn batch_parse_errors_identify_the_one_based_item() {
    for item in ["broken", "gain@0x1004=-1", "bias@4096=3"] {
        let error = batch_request("fixture", &["gain@0x1000=2".into(), item.into()]).unwrap_err();
        assert!(error.message().contains("第 2 项"), "{error}");
    }
}
