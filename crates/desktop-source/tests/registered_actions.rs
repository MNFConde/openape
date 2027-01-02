//! 用冻结的审批案例和可见按钮检查编译出的路由。任意输入不能自行选择能力或权限。
use openape_desktop_source::assist::query_buttons;
use openape_proto::{
    AssistedAction,
    registry::{ALL, Effect, QUERIES, Route, by_id, by_tool},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[test]
fn registered_actions_and_visible_queries_match_approved_fixtures()
-> Result<(), Box<dyn std::error::Error>> {
    let baseline: Value =
        serde_json::from_str(include_str!("../../../script/capability-baseline.json"))?;
    let mut unique = BTreeSet::new();
    for entry in ALL {
        assert!(unique.insert(entry.id), "{}", entry.id);
        let expected = &baseline[entry.id];
        assert_eq!(
            expected["interaction_lease"], entry.permissions.interaction,
            "{}",
            entry.id
        );
        assert_eq!(
            expected["write_lease"], entry.permissions.write,
            "{}",
            entry.id
        );
        assert_eq!(
            expected["human_confirmation"], entry.permissions.confirm,
            "{}",
            entry.id
        );
        assert_eq!(
            entry.permissions.confirm,
            entry.route.needs_approval(),
            "{}",
            entry.id
        );
        if let Some(tool) = entry.tool {
            assert_eq!(expected["mcp"], tool);
            assert_eq!(by_tool(tool).map(|c| c.id), Some(entry.id));
        } else {
            assert_eq!(entry.route, Route::Visual);
        }
    }
    assert_eq!(unique.len(), baseline.as_object().ok_or("基线")?.len());
    assert!(by_tool("not_registered").is_none());
    assert!(by_id("unknown.local").is_none());
    let mut cases = BTreeSet::new();
    for line in include_str!("support/approval.jsonl").lines() {
        let record: Value = serde_json::from_str(line)?;
        let action: AssistedAction = serde_json::from_value(json!({
            "name":record["name"], "arguments":record["arguments"]
        }))?;
        let entry = action.definition();
        assert!(entry.route.needs_approval());
        assert_eq!(record["name"], entry.tool.ok_or("工具名")?);
        assert_eq!(record["capability"], entry.id);
        assert!(cases.insert(entry.id));
    }
    assert_eq!(
        cases,
        ALL.iter()
            .filter(|c| c.route.needs_approval())
            .map(|c| c.id)
            .collect()
    );
    let buttons: Vec<_> = query_buttons().collect();
    assert_eq!(buttons.len(), QUERIES.len());
    let mut ids = BTreeSet::new();
    for ((kind, title), (action, label)) in buttons.into_iter().zip(QUERIES) {
        assert!(ids.insert(kind.capability()));
        assert_eq!(title, *label);
        assert!(!title.is_empty());
        let entry = action.definition();
        assert_eq!(kind.capability(), entry.id);
        assert_eq!(entry.route, Route::Query);
        assert_eq!(entry.effect, Effect::Read);
        assert!(!entry.permissions.write);
    }
    assert_eq!(
        ids,
        ALL.iter()
            .filter(|c| c.route == Route::Query)
            .map(|c| c.id)
            .collect()
    );
    Ok(())
}
