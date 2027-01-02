//! 工况页、选量、通道和本机路由的参数与权限组合。
use openape_proto::{AssistedAction::*, *};
mod support;
use support::check;

fn names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("s{i}")).collect()
}
#[test]
fn registry_uses_exact_keys_and_tool_permissions() {
    for tool in ["calibration_batch_write", "calibration_raw_write"] {
        let cap = registry::by_tool(tool).expect("受控写入");
        assert_eq!(cap.route, registry::Route::Approval);
        assert_eq!(cap.effect, registry::Effect::Write);
        assert!(cap.permissions.interaction && cap.permissions.write && cap.permissions.confirm);
        assert!(cap.local_tool.is_none());
    }
    for c in registry::ALL {
        assert!(std::ptr::eq(registry::by_id(c.id).expect("标识"), c));
        if let Some(tool) = c.tool {
            assert!(std::ptr::eq(registry::by_tool(tool).expect("工具"), c));
        }
    }
    assert!(registry::by_id("unknown/operation").is_none());
    assert!(registry::by_tool("unknown/tool").is_none());
}
#[test]
fn mapping_limits_and_field_diagnostics() {
    let bind = |channels: &str, objects: &str| {
        validate_view_action(&ProjectBindingPreview {
            channels: channels.into(),
            objects: objects.into(),
        })
    };
    let rows = |n| {
        names(n)
            .into_iter()
            .map(|s| format!("{s}=b"))
            .collect::<Vec<_>>()
            .join(";")
    };
    bind(&rows(64), &rows(256)).expect("最大行数");
    assert!(bind(&rows(65), "").is_err());
    assert!(bind("", &rows(257)).is_err());
    bind("a=b;; # skip; c=d;\r\n\t", "").expect("注释及空项");
    bind(&("#".to_owned() + &"a".repeat(16383)), "").expect("字节上限");
    bind("", &format!("{}={}", "a".repeat(256), "b".repeat(255))).expect("512字节");
    bind(&format!("{}=b", "a".repeat(64)), "").expect("64字节通道");
    for bad in [
        "a=b;a=c",
        "a=b\0",
        "a=b c",
        "a/b=c",
        "a=b\tc",
        &format!("a={}", "x".repeat(65)),
    ] {
        assert!(bind(bad, "").is_err());
    }
    for side in ["a=", "=b"] {
        assert!(bind(side, "").expect_err("缺失").contains("缺少源或目标"));
    }
    assert!(
        bind("a=b/c", "")
            .expect_err("通道")
            .contains("行逻辑通道名无效")
    );
    assert!(
        bind("", "a=b/")
            .expect_err("目标")
            .contains("行目标对象 ID 无效")
    );
}
#[test]
fn project_names_are_unique_across_export_groups() {
    for n in [0, 2048, 2049] {
        let mut measurements = names(n);
        let characteristics = measurements.pop().into_iter().collect();
        check(
            ProjectA2lExport {
                measurements,
                characteristics,
            },
            n == 2048,
        );
    }
    for (s, ok) in [
        ("a".repeat(256), true),
        ("a".repeat(257), false),
        (" a".into(), false),
        ("a\nb".into(), false),
        ("b".into(), false),
    ] {
        check(
            ProjectA2lExport {
                measurements: vec!["b".into()],
                characteristics: vec![s],
            },
            ok,
        );
    }
    for n in [256, 257] {
        check(
            ProjectCdfImport {
                text: "x".into(),
                names: names(n),
            },
            n == 256,
        );
    }
    for (s, ok) in [
        ("a".repeat(128), true),
        ("a".repeat(129), false),
        ("a ".into(), false),
        ("a\tb".into(), false),
        ("b".into(), false),
    ] {
        check(
            ProjectCdfImport {
                text: "x".into(),
                names: vec!["b".into(), s],
            },
            ok,
        );
    }
}
#[test]
fn panel_cells_and_undo_are_disjoint() {
    for (operation, sheet, cells, ok) in [
        (
            "select",
            "s".repeat(256),
            (65280..=65535).map(|i| (i, 65535)).collect(),
            true,
        ),
        ("select", "s".into(), vec![], false),
        ("select", "".into(), vec![(0, 0)], false),
        ("select", "s ".into(), vec![(0, 0)], false),
        ("select", "a\tb".into(), vec![(0, 0)], false),
        ("select", "s".into(), vec![(65536, 0)], false),
        ("select", "s".into(), vec![(0, 65536)], false),
        ("undo", "".into(), vec![], true),
        ("undo", "s".into(), vec![], false),
        ("undo", "".into(), vec![(0, 0)], false),
        ("write", "".into(), vec![], false),
    ] {
        check(
            WorkbenchCalibrationPanels {
                operation: operation.into(),
                sheet,
                cells,
            },
            ok,
        );
    }
}
#[test]
fn device_and_capture_requests() {
    for target in [1, 2] {
        check(
            CalibrationPageSet {
                expected: 1,
                target,
            },
            target == 2,
        );
        check(
            DaqEventsSwitch {
                list: 0,
                expected: 1,
                event: target.into(),
            },
            target == 2,
        );
    }
    for (channel, ok) in [
        ("a_:.".repeat(16), true),
        ("a".repeat(65), false),
        ("..".into(), false),
        ("a/b".into(), false),
        ("".into(), false),
    ] {
        check(SessionChannelProbe { channel }, ok);
    }
    for (divider, ids, ok) in [
        (1, names(128), true),
        (0, names(1), false),
        (1, vec![], false),
        (1, names(129), false),
        (1, vec!["s".repeat(128)], true),
        (1, vec!["s".repeat(129)], false),
        (1, vec!["a b".into()], false),
        (1, vec!["a\0b".into()], false),
        (1, vec!["a".into(); 2], false),
    ] {
        check(
            CaptureSet {
                event: 1,
                divider,
                ids,
            },
            ok,
        );
    }
}
#[test]
fn task_recording_and_follow_contracts() {
    for (task, ok) in [
        ("".into(), true),
        ("Af09".repeat(8), true),
        ("z".repeat(32), false),
        ("0".repeat(31), false),
    ] {
        check(TaskHistory { before: 0, task }, ok);
    }
    for n in [0, 1, 60, 61] {
        check(
            OperationHistory {
                follow_seconds: Some(n),
            },
            n == 1 || n == 60,
        );
    }
    for operation in ["start", "pause", "resume", "stop", "delete"] {
        check(
            RecordingLiveContinuous {
                operation: operation.into(),
            },
            operation != "delete",
        );
    }
}
#[test]
fn page_and_selection_field_sets() {
    use WorkbenchPageOperation::*;
    for (operation, required) in [
        (Snapshot, 0),
        (ClosePage, 0),
        (ShowPage, 1),
        (MovePage, 1),
        (AddPage, 4),
        (RenamePage, 4),
        (CopySelectionToPage, 2),
        (MoveSelectionToPage, 2),
        (TransferSignal, 26),
    ] {
        for mask in 0..32 {
            check(
                WorkbenchPages {
                    operation,
                    index: (mask & 1 != 0).then_some(0),
                    target: (mask & 2 != 0).then_some(1),
                    name: (mask & 4 != 0).then(|| "map".into()),
                    id: (mask & 8 != 0).then(|| "rpm".into()),
                    move_item: (mask & 16 != 0).then_some(false),
                },
                mask == required,
            );
        }
    }
    use WorkbenchSelectionOperation as S;
    for (operation, needed) in [
        (S::Snapshot, false),
        (S::ClearSelection, false),
        (S::ToggleSignal, true),
        (S::RemoveSignal, true),
        (S::ToggleCoaxis, true),
    ] {
        for present in [false, true] {
            check(
                WorkbenchSelection {
                    operation,
                    id: present.then(|| "rpm".into()),
                },
                present == needed,
            );
        }
    }
}
#[test]
fn cursor_contracts() {
    use WorkbenchTimelineOperation::*;
    for (operation, valid) in [
        (Snapshot, &[0][..]),
        (ClearCursors, &[0][..]),
        (Readout, &[7][..]),
        (SetCursors, &[2, 4, 6][..]),
    ] {
        for mask in 0..8 {
            check(
                WorkbenchTimelineCursors {
                    operation,
                    ids: names(if mask & 1 == 0 { 0 } else { 256 }),
                    a_us: (mask & 2 != 0).then_some(0),
                    b_us: (mask & 4 != 0).then_some(9),
                },
                valid.contains(&mask),
            );
        }
    }
}
