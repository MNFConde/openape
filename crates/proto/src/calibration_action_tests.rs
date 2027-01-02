use super::*;

fn entry(symbol: &str, address: &str, raw_hex: &str) -> CalibrationDatasetEntry {
    CalibrationDatasetEntry {
        symbol: symbol.into(),
        address: address.into(),
        raw_hex: raw_hex.into(),
    }
}

#[test]
fn calibration_readonly_actions_enforce_fixed_shapes_without_echo() {
    let valid = AssistedAction::CalibrationReadValues {
        symbols: vec!["cal_kp".into()],
    };
    assert!(validate_view_action(&valid).is_ok());

    let path_like = AssistedAction::CalibrationReadValues {
        symbols: vec!["/private/secret".into()],
    };
    let error = validate_view_action(&path_like).expect_err("路径不得作为符号");
    assert!(!error.contains("/private/secret"));

    let too_wide = AssistedAction::CalibrationStagePreview {
        edits: vec![CalibrationEdit {
            symbol: "cal_map".into(),
            values: vec![0.0; 65],
        }],
    };
    assert!(validate_view_action(&too_wide).is_err());

    let duplicate = AssistedAction::CalibrationReadValues {
        symbols: vec!["cal_kp".into(), "cal_kp".into()],
    };
    assert!(validate_view_action(&duplicate).is_err());
}

#[test]
fn calibration_dataset_inputs_are_inline_bounded_and_mode_matched() {
    let dataset = |mode, entries| CalibrationDatasetInput { mode, entries };
    let valid = AssistedAction::CalibrationDatasetDiff {
        left: dataset(
            CalibrationDatasetMode::WithA2l,
            vec![entry("cal_kp", "0x00001000", "0000c03f")],
        ),
        right: dataset(
            CalibrationDatasetMode::WithA2l,
            vec![entry("cal_kp", "0x00001000", "00002040")],
        ),
    };
    assert!(validate_view_action(&valid).is_ok());

    let mismatch = AssistedAction::CalibrationDatasetDiff {
        left: dataset(
            CalibrationDatasetMode::ElfOnly,
            vec![entry("cal_kp", "0x00001000", "0000c03f")],
        ),
        right: dataset(
            CalibrationDatasetMode::WithA2l,
            vec![entry("cal_kp", "0x00001000", "00002040")],
        ),
    };
    assert!(validate_view_action(&mismatch).is_err());

    let bad_address = AssistedAction::CalibrationDatasetDiff {
        left: dataset(
            CalibrationDatasetMode::WithA2l,
            vec![entry("cal_kp", "/tmp/data", "00")],
        ),
        right: dataset(
            CalibrationDatasetMode::WithA2l,
            vec![entry("cal_kp", "0x00001000", "01")],
        ),
    };
    let error = validate_view_action(&bad_address).expect_err("地址不得为路径");
    assert!(!error.contains("/tmp/data"));
}

#[test]
fn calibration_requests_round_trip_and_keep_independent_approval_policy() {
    use registry::{Effect, Permissions, Route};
    use serde_json::json;
    for (tool, id, writes, request) in [
        (
            "calibration_operating_point",
            "calibration.operating_point",
            false,
            json!({"op":"bind","sheet":0,"x":0,"x_axis":1}),
        ),
        (
            "calibration_versions",
            "calibration.versions",
            false,
            json!({"op":"branch","parent":0,"reason":"tuning"}),
        ),
        (
            "calibration_workflow",
            "calibration.workflow",
            true,
            json!({"operation":"start","template_id":"rpm-check","revision":u32::MAX}),
        ),
    ] {
        let wire = json!({"name":tool,"arguments":{"request":request}});
        let action: AssistedAction = serde_json::from_value(wire.clone()).unwrap();
        validate_view_action(&action).unwrap();
        assert_eq!(serde_json::to_value(&action).unwrap(), wire);
        let entry = action.definition();
        assert_eq!(entry.id, id);
        assert_eq!(entry.tool, Some(tool));
        assert_eq!(entry.route, Route::Approval);
        assert_eq!(
            entry.permissions,
            Permissions {
                interaction: writes,
                write: writes,
                confirm: true
            }
        );
        assert_eq!(
            entry.effect,
            if writes { Effect::Write } else { Effect::Local }
        );
        assert!(entry.private_arguments);
        for path in ["/arguments", "/arguments/request"] {
            let mut extra = wire.clone();
            extra.pointer_mut(path).unwrap()["approved"] = json!(true);
            assert!(serde_json::from_value::<AssistedAction>(extra).is_err());
        }
    }
}
