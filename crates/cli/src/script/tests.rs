use super::*;

#[test]
fn assisted_failures_keep_typed_diagnostics_and_legacy_text() {
    let code = FaultCode::from_const(Domain::Session, 53);
    let target = Target::session("main").with_field("value");
    let diagnostics = [
        Diagnostic::out_of_range(
            code,
            Severity::Error,
            "越界",
            target.clone(),
            "0..1".into(),
            "2".into(),
        ),
        Diagnostic::lease_expired(code, Severity::Error, "写权到期", target.clone(), "expired"),
        Diagnostic::timeout(
            code,
            Severity::Error,
            "超时",
            Some(target.clone()),
            "未收到回执",
        ),
        Diagnostic::rollback_failed(code, Severity::Error, "恢复失败", Some(target), ["x"], []),
    ];
    for diagnostic in diagnostics {
        let json = serde_json::to_value(&diagnostic).unwrap();
        let failure = ToolFailure::from_assisted(serde_json::from_value(json.clone()).unwrap());
        let response = failure.response();
        let fields = &response["structuredContent"];
        assert_eq!(fields["auto_retry_allowed"], false);
        for (key, value) in json.as_object().unwrap() {
            assert_eq!(&fields[key], value);
        }
        assert!(
            response["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(diagnostic.message())
        );
    }
    for code in ["MCP_DENIED", "MCP_READ_TIMEOUT", "MCP_READ_REJECTED"] {
        let failure =
            ToolFailure::from_assisted(serde_json::from_value(serde_json::json!(code)).unwrap());
        assert_eq!(failure.mcp_code, code);
    }
}

fn error_fields(failure: ToolFailure) -> serde_json::Value {
    let response = failure.response();
    assert_eq!(response["isError"], true);
    response["structuredContent"].clone()
}

#[test]
fn mcp_prefixes_and_unknown_use_conservative_retry() {
    let argument = error_fields(ToolFailure::from_text("MCP_ARGUMENT: bad".into()));
    assert_eq!(argument["mcp_code"], "MCP_ARGUMENT");
    assert_eq!(argument["code"], 9001);
    assert_eq!(argument["execution"], "rejected");
    assert_eq!(argument["retry"]["kind"], "after_condition");
    assert_eq!(argument["auto_retry_allowed"], false);

    let invalid = error_fields(ToolFailure::from_text("MCP_DENIED_EXTRA: bad".into()));
    assert_eq!(invalid["mcp_code"], "MCP_UNKNOWN");
    let unknown = error_fields(ToolFailure::from_text("plain error".into()));
    assert_eq!(unknown["mcp_code"], "MCP_UNKNOWN");
    assert_eq!(unknown["code"], 4053);
    assert_eq!(unknown["execution"], "unknown");
    assert_eq!(unknown["recovery"], "unknown");
    assert_eq!(unknown["retry"]["kind"], "never");
    assert_eq!(unknown["auto_retry_allowed"], false);

    let disconnected = error_fields(ToolFailure::from_text("MCP_DISCONNECTED: gone".into()));
    assert_eq!(disconnected["mcp_code"], "MCP_DISCONNECTED");
    assert_eq!(disconnected["code"], 4054);
    assert_eq!(disconnected["execution"], "unknown");
    assert_eq!(disconnected["retry"]["kind"], "after_verification");
    assert_eq!(disconnected["auto_retry_allowed"], false);
}

#[test]
fn script_errors_use_code_enum_and_keep_legacy_text() {
    let syntax = ScriptError::new(
        openape_script::Phase::Compile,
        openape_script::Code::SyntaxError,
        "bad script",
    );
    let failure = ToolFailure::from_script(&syntax);
    let legacy = failure.text.clone();
    let response = failure.response();
    assert_eq!(response["content"][0]["text"], legacy);
    let structured = &response["structuredContent"];
    assert_eq!(structured["mcp_code"], "syntax_error");
    assert_eq!(structured["code"], 4040);
    assert_eq!(structured["execution"], "rejected");
    assert_eq!(structured["retry"]["kind"], "never");
    assert_eq!(structured["auto_retry_allowed"], false);
    assert_eq!(structured["details"]["phase"], "compile");
    assert_eq!(structured["details"]["script_code"], "syntax_error");

    let timeout = ScriptError::new(
        openape_script::Phase::Host,
        openape_script::Code::Timeout,
        "slow",
    );
    let structured = error_fields(ToolFailure::from_script(&timeout));
    assert_eq!(structured["mcp_code"], "timeout");
    assert_eq!(structured["code"], 4043);
    assert_eq!(structured["execution"], "failed");
    assert_eq!(structured["retry"]["kind"], "after_condition");
    assert_eq!(structured["auto_retry_allowed"], false);
}

#[test]
fn unreadable_script_keeps_file_target() {
    let fault = unreadable("/tmp/demo.lua", "权限不足");
    let diagnostic = Diagnostic::from_fault(&fault);
    let target = diagnostic.target().expect("path 应提升为文件对象");
    assert_eq!(target.kind(), openape_diag::ObjectKind::File);
    assert_eq!(target.id(), "/tmp/demo.lua");
}

#[test]
fn mcp_script_file_error_keeps_file_target() {
    let response = error_fields(
        ToolFailure::from_text("MCP_ARGUMENT: 无法读取脚本文件 demo.lua".into())
            .with_target(Target::file("demo.lua")),
    );
    assert_eq!(response["mcp_code"], "MCP_ARGUMENT");
    assert_eq!(response["target"]["kind"], "file");
    assert_eq!(response["target"]["id"], "demo.lua");
}

#[test]
fn script_probe_keeps_check_diagnostics_without_host_paths() {
    let ok: serde_json::Value =
        serde_json::from_str(&probe(vectors::VECTOR_SCRIPT)).expect("probe JSON");
    assert_eq!(ok["ok"], true);
    assert!(ok["capabilities"].is_object());
    assert!(ok["limits"].is_object());
    assert!(ok["engine"].as_str().is_some_and(|value| !value.is_empty()));
    assert!(ok["detail"].is_string());

    let bad: serde_json::Value =
        serde_json::from_str(&probe("local x = ")).expect("probe error JSON");
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["phase"], "compile");
    assert!(bad["error"]["code"].is_string());
    assert!(!bad.to_string().contains("/tmp/"));
}

#[test]
fn local_probe_arguments_reject_paths_without_echo() {
    let error = probe_source_argument(&serde_json::json!({
        "path": "/tmp/private-script.lua"
    }))
    .expect_err("path 必须拒绝");
    assert!(error.text.starts_with("MCP_ARGUMENT"));
    assert!(!error.text.contains("private-script"));
    assert!(!error.text.contains("/tmp"));

    let doctor: serde_json::Value = serde_json::from_str(&doctor_snapshot()).expect("doctor JSON");
    assert_eq!(doctor["schema_version"], 1);
    assert_eq!(doctor["kind"], "diagnostics_doctor");
    assert_eq!(doctor["read_only"], true);
    let checks = doctor["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 5);
    for check in checks {
        let name = check["name"].as_str().expect("name");
        let outcome = check["outcome"].as_str().expect("outcome");
        let detail = check["detail"].as_str().expect("detail");
        assert_eq!(doctor_public_detail(name, outcome), detail);
        assert!(!detail.contains('/'));
        assert!(!detail.contains("://"));
    }
}

#[test]
fn local_tools_reject_authority_arguments_and_unknown_names_before_execution() {
    let mut names = Vec::new();
    for entry in openape_proto::registry::ALL {
        if entry.local_tool.is_none() {
            assert_ne!(entry.route, openape_proto::registry::Route::Session);
            continue;
        }
        assert_eq!(entry.route, openape_proto::registry::Route::Session);
        assert_eq!(entry.effect, openape_proto::registry::Effect::Read);
        assert!(
            !entry.permissions.confirm
                && !entry.permissions.interaction
                && !entry.permissions.write
        );
        let name = entry.tool.expect("本机入口必须有工具名");
        names.push(name);
        let request = serde_json::json!({"params":{"name":name,
            "arguments":{"source":vectors::VECTOR_SCRIPT,"write_lease":"must-not-leak"}}});
        let error = call_tool(&request).expect_err("拒绝附加权限");
        assert_eq!(error.mcp_code, "MCP_ARGUMENT", "{name}");
        assert!(!error.text.contains("must-not-leak"));
    }
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "adapter_vector_cases",
            "diagnostics_doctor",
            "script_capabilities",
            "script_check",
            "script_probe",
            "script_samples",
            "script_verify"
        ]
    );
    for name in ["script_probe ", "script_execute", "Script_Check", ""] {
        let request = serde_json::json!({"params":{"name":name}});
        let error = call_tool(&request).expect_err("未登记工具必须拒绝");
        assert_eq!(error.mcp_code, "MCP_ARGUMENT");
        assert!(error.text.contains("未知工具"));
    }
}

#[test]
fn probe_limit_counts_utf8_bytes_without_truncating_source() {
    for source in ["a".repeat(262_144), "é".repeat(131_072)] {
        let arguments = serde_json::json!({"source":source});
        assert_eq!(probe_source_argument(&arguments).ok(), Some(source.clone()));
        let oversized = serde_json::json!({"source":source + "x"});
        assert!(probe_source_argument(&oversized).is_err());
    }
    assert!(probe_source_argument(&serde_json::json!({"source":""})).is_err());
}

#[test]
fn probe_uses_the_first_standard_frame_and_a_new_epoch() {
    let batch = synthetic_batch();
    assert_eq!((batch.batch_no, batch.seq, batch.epoch), (1, 1, 1));
    assert_eq!(batch.frames[0].id, 0x123);
    assert!(!batch.frames[0].extended);
}

#[test]
fn either_big_endian_case_name_reports_the_correct_topic() {
    for case in ["rpm_be", "big_motorola"] {
        let report = vectors::VerifyReport {
            cases: 1,
            divergences: vec![vectors::Divergence {
                case: case.into(),
                detail: "偏差".into(),
            }],
        };
        assert!(
            vector_fault(&report)
                .context("topic")
                .unwrap()
                .starts_with("端序")
        );
    }
}

#[test]
fn unconfirmed_operation_cannot_report_structured_success() {
    let fields = error_fields(ToolFailure::from_text("MCP_UNKNOWN: 未确认".into()));
    assert_eq!(fields["ok"], false);
    assert_eq!(fields["auto_retry_allowed"], false);
}
