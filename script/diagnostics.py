"""冻结软件诊断清单，执行并复核逐项证据。"""
import hashlib
import json
import math
import os
import re
import socket
import subprocess
import tempfile
import time


CASES = (
    ("M9-04.13", "desktop_session", "desktop_takeover_revokes_cli_without_replaying_changes"),
    ("M9-03.17", "lifecycle", "concurrent_same_key_compiles_once"),
    ("M5-30.03", "native_xcp", "a_native_device_runs_connect_read_write_daq_and_disconnect_without_a_bus"),
    ("M9-01", "native_xcp", "a_native_source_refuses_raw_frames_and_dbc_instead_of_faking_can"),
    ("M9-02.08", "config_tx", "a_dry_run_check_opens_nothing_writes_nothing_and_keeps_the_revision"),
    ("M9-02.08", "config_tx", "a_stale_or_mismatched_request_is_refused_with_zero_dispatch_and_zero_publish"),
    ("M9-02", "config_tx", "rollback_returns_to_the_previous_effective_config_and_bumps_the_revision"),
    ("M9-02", "config_tx", "a_failed_snapshot_write_dispatches_and_publishes_nothing"),
    ("M9-02", "config_tx", "the_startup_scan_closes_software_intents_and_freezes_device_ones"),
    ("M9-03", "lifecycle", "deadline_drops_late_results_without_committing"),
    ("M9-03", "lifecycle", "hot_swap_stateful_rejects_incompatible_state_and_keeps_old"),
    ("M9-03", "lifecycle", "stateful_pauses_on_gap_and_resumes_only_at_safe_point"),
    ("M9-04.13", "lease", "interaction_lease_blocks_anonymous_operations_and_human_takeover_resets_write_lease"),
    ("M9-05.09", "native_xcp", "a_reconnect_rebuilds_the_link_and_read_only_subscriptions_only"),
    ("M9-06.03", "native_xcp", "a_restore_that_comes_back_with_another_layout_stops_the_capture"),
    ("M9-06.03", "transaction", "rollback_failure_reports_the_only_unrestored_hex_address"),
    ("M9-06.05", "runtime_e2e", "crash_preserves_completed_recording_and_audit_without_replaying_writes"),
    ("M9-04.10", "transaction", "replayed_batch_write_downloads_once_audits_each_item_and_rejects_changed_params"),
    ("M9-05.09", "control", "disconnect_cancels_connect_waiting_for_first_ecu_reply_without_restoring_write_lease"),
    ("M9-07", "transaction", "udp_simulation_restores_original_and_reconnects_without_replaying_writes"),
    ("M9-07", "demo", "demo_loads_the_fixture_project_and_streams_a_moving_curve"),
    ("M9-07", "demo", "demo_project_catalog_and_configuration_use_existing_services"),
    ("M9-07", "runtime_e2e", "dynamic_udp_session_records_and_reopens_mf4"),
    ("M9-07", "transaction", "write_batch_respects_lease_protection_pages_readback_and_audit"),
    ("M9-07", "transaction", "partial_second_write_rolls_back_both_addresses_in_reverse_order"),
    ("M9-07", "demo", "demo_calibration_write_reads_back_through_the_service"),
    ("M9-07", "demo", "demo_can_restart_its_private_loopback_after_disconnect"),
    ("M9-07", "demo", "restart_keeps_past_audit_without_replaying_its_write"),
    ("M9-05", "lifecycle", "upstream_loss_pauses_stateful_scripts_even_when_local_batch_ids_are_contiguous"),
    ("M9-03.04", "script_intent", "rejections_never_touch_the_device"),
    ("M9-03.04", "script_intent", "accepted_intent_goes_through_the_write_entry_and_leaves_audit"),
    ("M9-03.04", "script_intent", "unknown_device_outcome_is_unconfirmed_and_not_replayed"),
    ("M9-03.02", "vectors", "compile_error_carries_phase_code_and_location"),
    ("M9-03.02", "vectors", "missing_entry_is_reported_at_compile_time"),
    ("M9-03.03", "vectors", "wire_roundtrip_and_rejections"),
    ("M9-03.03", "vectors", "batch_order_and_generation_are_enforced"),
    ("M9-03.03", "vectors", "escalation_intent_is_rejected_without_commit"),
    ("M9-03.03", "vectors", "snapshot_and_options_roundtrip"),
    ("M9-03.07", "isolation", "infinite_loop_is_killed_and_host_continues"),
    ("M9-03.07", "isolation", "memory_exhaustion_is_a_contained_error"),
    ("M9-03.07", "isolation", "compile_failure_stays_local"),
    ("M9-03.07", "isolation", "state_and_engine_survive_a_worker_kill"),
    ("M9-03.07", "isolation", "engine_limits_are_enforced_in_process"),
    ("M9-03.07", "isolation", "replayed_batch_after_worker_kill_is_rejected"),
    ("M9-03.07", "isolation", "memory_limit_survives_reinstantiation"),
    ("M9-03.07", "sandbox", "escape_attempts_all_fail_without_side_effects"),
    ("M9-03.07", "sandbox", "compile_and_run_are_separate_roles"),
    ("M9-03.17", "lifecycle", "cache_hits_after_first_compile"),
    ("M9-03.17", "lifecycle", "corrupted_artifact_is_recompiled_and_never_executed"),
    ("M9-03.17", "lifecycle", "version_platform_and_mapping_changes_recompile"),
    ("M9-03.18", "lifecycle", "hot_swap_switches_stateless_between_batches"),
    ("M9-03.18", "lifecycle", "rollback_with_open_intents_disables_pending_review"),
    ("M9-03.14", "lifecycle", "stateless_keeps_only_the_latest_pending_batch"),
    ("M9-06.03", "mixed", "one_log_one_clock_and_one_catalog"),
    ("M9-06.03", "mixed", "telemetry_projects_daq_with_can_filter_applied_only_to_can"),
    ("M9-06.03", "mixed", "telemetry_rejects_can_filter_without_dbc_or_capture"),
    ("M9-06.03", "mixed", "dbc_only_does_not_invent_a_calibration_target"),
    ("M9-06.03", "recording", "a_recording_file_streams_points_for_the_named_channel"),
    ("M9-06.03", "recording", "unknown_channel_names_the_available_ones"),
    ("M9-06.03", "recording", "missing_file_is_not_found"),
)
RECOVERY = {
    "demo_calibration_write_reads_back_through_the_service": dict(
        before="00 00 c0 3f", written="00 00 20 40", restored="00 00 c0 3f", audits=2),
    "udp_simulation_restores_original_and_reconnects_without_replaying_writes": dict(
        before="1234", written="abcd", restored="1234", audits=2, downloads=2, reconnected=True),
}
TARGETS = sorted({target for _, target, _ in CASES})
GUIDE = "session-guide"
SUMMARY = dict(request_ids=list(range(1, 10)), revisions=[0, 1, 2],
               probe="probe_unavailable", restored=True, reacquired=True)
SIMULATION = {"demo": "virtual-bus", "transaction": "udp-sim-ecu",
              "runtime_e2e": "udp-sim-ecu", "native_xcp": "native-fake",
              "lease": "udp-sim-ecu", "control": "udp-probe",
              "script_intent": "udp-sim-ecu", "mixed": "replay"}
GUIDE_OPS = (
    "capabilities",
    "effective",
    "check",
    "probe",
    "apply",
    "effective",
    "rollback",
    "effective",
    "exit",
)


def executable(platform, name):
    return name + (".exe" if platform == "windows" else "")


def require(condition, message="诊断证据与预期不符"):
    if not condition:
        raise ValueError(message)


def digest(path):
    require(path.is_file() and not path.is_symlink())
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def plan(root, platform, commit, package_hash):
    tests = root / ("tests-" + platform)
    build = tests / "build.json"
    require(tests.is_dir() and not tests.is_symlink(), "测试夹具目录无效")
    require(build.is_file() and not build.is_symlink(), "缺少测试构建清单")
    require(json.loads(build.read_bytes()) == dict(commit=commit, platform=platform),
            "测试夹具与提交或平台不匹配")
    inputs = {t: digest(tests / executable(platform, t)) for t in TARGETS}
    inputs[GUIDE] = package_hash
    steps = (*CASES, ("M9-04", GUIDE, "guide_and_reacquire"))
    identifiers = [f"{step}/{target}/{name}" for step, target, name in steps]
    attachments = [f"{target}-{name}.log" for _, target, name in steps]
    require(len(identifiers) == len(set(identifiers)), "诊断用例重复")
    require(len(attachments) == len(set(attachments)), "诊断附件重复")
    require(GUIDE not in TARGETS, "随包指南与测试夹具重名")
    return [
        dict(schema_version=1, case_id=f"{step}/{target}/{name}/{platform}",
             commit=commit, platform=platform, target=target, expected=name,
             layer="package" if target in (GUIDE, "runtime_e2e") else "integration",
             simulation=SIMULATION.get(target, "software"),
             input_sha256=inputs[target], manifest_sha256=package_hash,
             attachment=f"{target}-{name}.log",
             **({"recovery": RECOVERY[name]} if name in RECOVERY else {}))
        for step, target, name in steps
    ]


def redact(rows):
    require(isinstance(rows, list) and len(rows) == 9 and all(isinstance(r, dict) for r in rows))
    require([r.get("request_id") for r in rows] == SUMMARY["request_ids"])
    require([r.get("status") for r in rows] == ["ok"] * 3 + ["error"] + ["ok"] * 5)
    require(rows[3].get("code") == SUMMARY["probe"] and rows[8].get("result") == "exit")
    results = [r.get("result") for r in rows]
    require(all(isinstance(results[i], dict) for i in range(8)))
    require(all(results[i].get("committed") is True for i in (4, 6)))
    require(results[3].get("ok") is False)
    require([results[i].get("config_revision") for i in (1, 5, 7)] == SUMMARY["revisions"])
    original, changed, restored = (results[i].get("digest") for i in (1, 5, 7))
    require(original and changed and original != changed and original == restored)
    require(results[2].get("digest") == original and results[2].get("valid") is True)
    require(all(isinstance(results[i].get("config"), dict) for i in (4, 6)))
    require(results[4].get("digest") == changed and results[4]["config"].get("digest") == changed)
    require(results[6].get("digest") == original and results[6]["config"].get("digest") == original)
    require(results[4]["config"].get("config_revision") == SUMMARY["revisions"][1])
    require(results[6]["config"].get("config_revision") == SUMMARY["revisions"][2])
    return {k: v for k, v in SUMMARY.items() if k != "reacquired"}


def guide_commands(text):
    commands = [line for line in text.splitlines() if line.startswith("{")]
    require(len(commands) == len(GUIDE_OPS), "随包指南请求数量不符")
    for request_id, (line, op) in enumerate(zip(commands, GUIDE_OPS), 1):
        try:
            item = json.loads(line)
        except json.JSONDecodeError as error:
            raise ValueError("随包指南请求不是合法 JSON") from error
        require(isinstance(item, dict) and type(item.get("request_id")) is int
                and item["request_id"] == request_id, "随包指南请求编号不符")
        require(item.get("op") == op, "随包指南操作顺序不符")
    return commands


def discover_guide(package, platform, address):
    cli = package / executable(platform, "openape")
    require(cli.is_file() and not cli.is_symlink(), "随包 CLI 缺失")
    env = dict(os.environ, COLUMNS="200")

    def run(*arguments):
        result = subprocess.run(
            [cli, *arguments], encoding="utf8", capture_output=True,
            timeout=30, check=False, env=env,
        )
        require(result.returncode == 0, "随包 CLI 指引不可用")
        return result.stdout

    top = run("--help")
    require(re.search(r"\bsession\s+--guide\b", top), "顶层帮助未提示 session --guide")
    session_help = run("session", "--help")
    require("--guide" in session_help, "session 帮助未列出 --guide")
    skill = package / "skills/openape-session/SKILL.md"
    require(skill.is_file() and not skill.is_symlink(), "随包指南文件缺失")
    expected = skill.read_text(encoding="utf8")
    output = run(f"--via-daemon=http://{address}", "session", "--guide")
    require(output == expected, "CLI 指南与随包指南不一致")
    return guide_commands(output)


def guide(package, platform, daemon):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = sock.getsockname()
    addr = f"127.0.0.1:{address[1]}"
    cli = [package / executable(platform, "openape"), "--via-daemon=http://" + addr, "session"]
    commands = discover_guide(package, platform, addr)
    with tempfile.TemporaryDirectory(dir=package.parent) as state:
        proc = subprocess.Popen([daemon, "--listen", addr, "--state-dir", state],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(200):
                require(proc.poll() is None)
                try:
                    with socket.create_connection(address, timeout=.2):
                        break
                except OSError:
                    time.sleep(.05)
            else:
                raise ValueError("诊断服务未启动")

            def session(lines):
                result = subprocess.run(cli, input="\n".join(lines) + "\n", encoding="utf8",
                                        capture_output=True, timeout=30, check=True)
                return [json.loads(line) for line in result.stdout.splitlines()]

            report = redact(session(commands))
            again = session([commands[0], commands[-1]])
            require(len(again) == 2 and all(r["status"] == "ok" for r in again))
            require(again[0]["result"]["config_revision"] == 2 and again[1]["result"] == "exit")
            return json.dumps(dict(report, reacquired=True), sort_keys=True).encode()
        finally:
            proc.terminate()
            proc.wait(timeout=10)


def recovery_evidence(case, log):
    entries = [line for line in log.splitlines() if line.startswith("OPENAPE_RECOVERY")]
    if case["expected"] not in RECOVERY:
        require(not entries, "非恢复用例包含恢复证据")
        return {}
    require(len(entries) == 1 and entries[0].startswith("OPENAPE_RECOVERY "), "恢复证据条数不符")
    try:
        measured = json.loads(entries[0][len("OPENAPE_RECOVERY "):])
    except json.JSONDecodeError as error:
        raise ValueError("恢复实测记录不是合法 JSON") from error
    require(json.dumps(measured, sort_keys=True) == json.dumps(RECOVERY[case["expected"]], sort_keys=True))
    return {"observed": measured}


def test_log_ok(case, log):
    expected = case["expected"]
    lines = log.splitlines()
    require(lines.count("running 1 test") == 1, "缺少或重复测试运行头")
    require(re.findall(r"^test (.+) \.\.\. .*?$", log, re.M) == [expected], "测试名与预期不符")
    require(lines.count(f"test {expected} ... ok") == 1, "测试通过行缺失或重复")
    results = [line for line in lines if line.startswith("test result: ")]
    require(len(results) == 1, "测试结果行缺失或重复")
    require(re.fullmatch(
        r"test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; "
        r"\d+ filtered out(?:; finished in \d+(?:\.\d+)?s)?",
        results[0],
    ), "测试存在跳过、失败或数量不符")
    require(
        lines.index("running 1 test") < lines.index(f"test {expected} ... ok")
        < lines.index(results[0]),
        "测试输出顺序异常",
    )


def run(root, platform, commit):
    raw_package = root / platform
    require(raw_package.is_dir() and not raw_package.is_symlink(), "候选包目录无效")
    package = raw_package.resolve()
    commit_file = package / "COMMIT"
    require(commit_file.is_file() and not commit_file.is_symlink(), "候选包缺少 COMMIT")
    require(commit_file.read_text(encoding="utf8").strip() == commit, "候选包提交不匹配")
    daemon = package / executable(platform, "openaped")
    worker = package / executable(platform, "openape-script-worker")
    manifest = digest(package / "SHA256SUMS")
    cases = plan(root, platform, commit, manifest)
    directory = root / ("diagnostics-" + platform)
    directory.mkdir()
    (directory / "plan.json").write_text(json.dumps(cases, indent=2))
    for row in cases:
        start = time.monotonic()
        target = row["target"]
        path = directory / row["attachment"]
        if target == GUIDE:
            path.write_bytes(guide(package, platform, daemon))
        else:
            binary = root / ("tests-" + platform) / executable(platform, target)
            require(digest(binary) == row["input_sha256"], "测试夹具摘要与预期结果不匹配")
            # Windows 的 WSL 共享目录不支持系统文件锁。临时状态使用执行端本地卷。
            with path.open("xb") as output, tempfile.TemporaryDirectory(prefix="openape-diag-") as scratch:
                display = ["--show-output"] if row["expected"] in RECOVERY else []
                subprocess.run([binary, "--exact", row["expected"], "--color", "never", *display],
                               env=dict(os.environ, TMPDIR=scratch, TMP=scratch, TEMP=scratch,
                                        OPENAPE_TEST_DAEMON=str(daemon),
                                        OPENAPE_TEST_WORKER=str(worker),
                                        OPENAPE_TEST_CLI=str(package / executable(platform, "openape"))),
                               stdout=output, stderr=subprocess.STDOUT, timeout=180, check=True)
        row.update(recovery_evidence(row, path.read_text(encoding="utf8")))
        row.update(status="passed", elapsed=time.monotonic() - start, exit_code=0, sha256=digest(path))
    require(digest(package / "SHA256SUMS") == manifest, "诊断期间候选包摘要发生变化")
    (directory / "results.json").write_text(json.dumps(cases, indent=2))
    return verify(root, platform, commit, manifest)


def verify(root, platform, commit, package_hash):
    directory = root / ("diagnostics-" + platform)
    require(not directory.is_symlink())

    def read(name):
        path = directory / name
        require(not path.is_symlink())
        return json.loads(path.read_bytes())

    cases = plan(root, platform, commit, package_hash)
    require(read("plan.json") == cases)
    rows = read("results.json")
    require(isinstance(rows, list) and len(rows) == len(cases))
    for case, row in zip(cases, rows):
        path = directory / case["attachment"]
        require(isinstance(row, dict))
        require(path.parent == directory and not path.is_symlink())
        elapsed = row.get("elapsed")
        require(type(elapsed) in (int, float) and math.isfinite(elapsed) and elapsed >= 0)
        expected_hash = digest(path)
        log = path.read_text(encoding="utf8")
        observed = recovery_evidence(case, log)
        require(row == dict(case, elapsed=elapsed, status="passed", exit_code=0, sha256=expected_hash,
                            **observed))
        if case["target"] == GUIDE:
            require(log == json.dumps(SUMMARY, sort_keys=True))
        else:
            test_log_ok(case, log)
    return len(cases)
