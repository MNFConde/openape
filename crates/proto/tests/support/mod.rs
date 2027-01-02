use openape_proto::{AssistedAction, validate_view_action};

pub(super) fn check(action: AssistedAction, accepted: bool) {
    let result = validate_view_action(&action);
    if accepted {
        assert_eq!(result, Ok(()), "{action:?}");
    } else {
        assert!(
            matches!(&result, Err(detail) if detail.starts_with("MCP_ARGUMENT:")),
            "{action:?} 应在审批前拒绝，实际返回 {result:?}"
        );
    }
}
