//! 标定、恢复和原始写请求的静态边界，设备授权另行复核。
use openape_proto::{AssistedAction::*, *};
mod support;
use support::check;

#[test]
fn scalar_and_read_limits() {
    for (symbol, ok) in [
        ("测".repeat(21) + "_", true),
        ("x".repeat(65), false),
        ("A.b_2".into(), true),
    ] {
        check(
            CalibrationWrite {
                symbol,
                expected: 1.,
                value: 2.,
            },
            ok,
        );
    }
    for n in [0, 16, 17] {
        check(
            CalibrationReadValues {
                symbols: (0..n).map(|i| format!("v{i}")).collect(),
            },
            n == 16,
        );
    }
    for n in [64, 65] {
        check(
            CalibrationReadValues {
                symbols: vec!["x".repeat(n)],
            },
            n == 64,
        );
    }
    for (s, v) in [
        ("0XFFFFFFFF", Some(u32::MAX)),
        ("0x000000001", None),
        ("0x+1", None),
        ("0x", None),
    ] {
        assert_eq!(parse_memory_read_address(s), v);
    }
}
#[test]
fn batch_requires_exact_shape_and_shared_budget() {
    let item = |i: usize, n: usize| BatchChange {
        symbol: format!("v{i}"),
        shape: vec![1, 1, 1, 1, n as u32],
        values: vec![1.; n],
        expected: vec![0.; n],
    };
    for (count, width, ok) in [(256, 4, true), (257, 1, false), (205, 5, false)] {
        check(
            CalibrationBatchWrite {
                changes: (0..count).map(|i| item(i, width)).collect(),
            },
            ok,
        );
    }
    let mut zero = item(0, 0);
    zero.shape = vec![0];
    let mut six = item(1, 1);
    six.shape = vec![1; 6];
    for invalid in [zero, six] {
        check(
            CalibrationBatchWrite {
                changes: vec![invalid],
            },
            false,
        );
    }
}
#[test]
fn staging_checks_each_symbol_and_the_total() {
    for (count, width, ok) in [
        (0, 1, false),
        (16, 16, true),
        (17, 1, false),
        (4, 64, true),
        (1, 65, false),
        (5, 52, false),
    ] {
        check(
            CalibrationStagePreview {
                edits: (0..count)
                    .map(|i| CalibrationEdit {
                        symbol: format!("m{i}"),
                        values: vec![1.; width],
                    })
                    .collect(),
            },
            ok,
        );
    }
    for (s, v) in [("a", 1.), ("b", f64::NAN), ("b", f64::INFINITY)] {
        check(
            CalibrationStagePreview {
                edits: vec![
                    CalibrationEdit {
                        symbol: "a".into(),
                        values: vec![1.],
                    },
                    CalibrationEdit {
                        symbol: s.into(),
                        values: vec![v],
                    },
                ],
            },
            false,
        );
    }
}
fn data(n: usize) -> CalibrationDatasetInput {
    CalibrationDatasetInput {
        mode: CalibrationDatasetMode::WithA2l,
        entries: (0..n)
            .map(|i| CalibrationDatasetEntry {
                symbol: format!("m{i}"),
                address: format!("0x{:08X}", i * 32),
                raw_hex: "00".into(),
            })
            .collect(),
    }
}
#[test]
fn raw_writes_are_single_entry_and_restores_require_matching_modes_and_counts() {
    for n in [0, 1, 2, 64, 65] {
        let expected = data(n);
        let mut target = data(n);
        for e in &mut target.entries {
            e.raw_hex = "FF".into();
        }
        check(
            CalibrationRawWrite {
                expected: expected.clone(),
                target: target.clone(),
            },
            n == 1,
        );
        check(
            ScriptIntentWrite {
                expected: expected.clone(),
                target: target.clone(),
                source: "return 1".into(),
            },
            n == 1,
        );
        check(
            CalibrationDatasetRestore { expected, target },
            (1..=64).contains(&n),
        );
    }
    let mut other = data(1);
    other.mode = CalibrationDatasetMode::ElfOnly;
    let mut duplicate = data(2);
    duplicate.entries[1].symbol = "m0".into();
    for target in [other, data(2), duplicate] {
        check(
            CalibrationDatasetRestore {
                expected: data(1),
                target,
            },
            false,
        );
    }
    let mut invalid = data(2);
    invalid.entries[1].symbol = "m0".into();
    check(
        CalibrationDatasetRestore {
            expected: data(2),
            target: invalid,
        },
        false,
    );
}
#[test]
fn address_and_hex_are_validated_before_decoding() {
    for (address, hex, ok) in [
        ("0Xffffffff", "FF".into(), true),
        ("0x1", "AB".repeat(32), true),
        ("0x", "AB".into(), false),
        ("0x000000000", "AB".into(), false),
        ("0xG", "AB".into(), false),
        ("0x1", "".into(), false),
        ("0x1", "abc".into(), false),
        ("0x1", "00".repeat(33), false),
        ("0x1", "GG".into(), false),
    ] {
        let mut expected = data(1);
        expected.entries[0].address = address.into();
        if ok {
            expected.entries[0].raw_hex = "00".repeat(hex.len() / 2);
        }
        let mut target = expected.clone();
        target.entries[0].raw_hex = hex;
        check(CalibrationRawWrite { expected, target }, ok);
    }
}
#[test]
fn approval_rejects_invalid_operation_and_script_inputs() {
    for (operation_id, ok) in [
        ("a_-2".repeat(16), true),
        ("x".repeat(65), false),
        ("a/b".into(), false),
        ("".into(), false),
    ] {
        check(
            AdapterConfigRollback {
                operation_id,
                expected_revision: 1,
            },
            ok,
        );
    }
    for (operation, source, ok) in [
        ("deploy", "return 1", true),
        ("trial", " \t", false),
        ("trial", "a\0", false),
        ("rollback", "", true),
        ("run", "", false),
    ] {
        check(
            ScriptHostRuntime {
                operation: operation.into(),
                source: source.into(),
            },
            ok,
        );
    }
    for (source, ok) in [
        ("a".repeat(65536), true),
        ("测".repeat(21846), false),
        ("x".repeat(65537), false),
    ] {
        assert_eq!(validate_config_check_input(&source).is_ok(), ok);
    }
}
