"""M5-36 统一回归矩阵、场景执行与汇总门禁测试。"""

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT_DIR = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location(
    "openape_regression",
    SCRIPT_DIR / "regression.py",
)
assert SPEC is not None and SPEC.loader is not None
regression = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = regression
SPEC.loader.exec_module(regression)


def cargo_result(passed=0, failed=0, ignored=0):
    status = "ok" if failed == 0 else "FAILED"
    return (
        f"test result: {status}. {passed} passed; {failed} failed; "
        f"{ignored} ignored; 0 measured; 0 filtered out; finished in 0.01s"
    )


def run_python(source, exit_code=0):
    script = source
    if exit_code:
        script += f"\nraise SystemExit({exit_code})"
    return regression.CommandSpec((sys.executable, "-X", "utf8", "-c", script))


def make_scenario(
    scenario_id,
    commands,
    *,
    case_mode="tests",
    required_on=("linux",),
    timeout_seconds=10,
):
    return regression.Scenario(
        id=scenario_id,
        requirement=f"test · {scenario_id}",
        description=f"测试场景 {scenario_id}",
        required_on=required_on,
        commands=tuple(commands),
        case_mode=case_mode,
        timeout_seconds=timeout_seconds,
    )


def make_report(
    scenario_id,
    platform="linux",
    *,
    commit="deadbeef",
    status="passed",
    passed=1,
    failed=0,
    skipped=0,
    exit_code=0,
    failure_log="",
    skip_reason=None,
):
    scenario = regression.find_scenario(scenario_id)
    assert scenario is not None
    return {
        "schema_version": regression.SCHEMA_VERSION,
        "kind": "regression-scenario",
        "scenario": scenario_id,
        "requirement": scenario.requirement,
        "commit": commit,
        "platform": platform,
        "machine": "x86_64",
        "required": platform in scenario.required_on,
        "status": status,
        "case_count": passed + failed + skipped,
        "counts": {
            "passed": passed,
            "failed": failed,
            "skipped": skipped,
        },
        "exit_code": exit_code,
        "failure_log": failure_log,
        "skip_reason": skip_reason,
    }


def complete_reports(platform, *, commit="deadbeef", overrides=None):
    overrides = overrides or {}
    reports = []
    for scenario in regression.required_scenarios(platform):
        if scenario.id in overrides:
            reports.append(overrides[scenario.id])
        else:
            reports.append(make_report(scenario.id, platform, commit=commit))
    return reports


def invoke_main(argv):
    stdout = io.StringIO()
    stderr = io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        code = regression.main(argv)
    return code, stdout.getvalue(), stderr.getvalue()


def selected_test_targets(scenario, package):
    targets = set()
    for command in scenario.commands:
        argv = command.argv
        if len(argv) < 2 or argv[0] != "cargo" or argv[1] != "test":
            continue
        if package not in argv:
            continue
        for index, value in enumerate(argv[:-1]):
            if value == "--test":
                targets.add(argv[index + 1])
    return targets


class MatrixTests(unittest.TestCase):
    def test_clean_checkout_builds_worker_before_script_intent(self):
        for platform in ("linux", "windows"):
            scenario = next(
                case for case in regression.required_scenarios(platform)
                if case.id == "cli-daemon"
            )
            commands = [command.argv for command in scenario.commands]
            worker = next(i for i, args in enumerate(commands)
                          if "openape-script" in args and "lifecycle" in args)
            intent = next(i for i, args in enumerate(commands) if "script_intent" in args)
            desktop = next(i for i, args in enumerate(commands) if "assisted_script" in args)
            self.assertIn("--lib", commands[worker], platform)
            self.assertLess(worker, intent, platform)
            self.assertLess(worker, desktop, platform)

    def test_clean_checkout_builds_web_before_daemon_stream(self):
        ids = [scenario.id for scenario in regression.required_scenarios("linux")]
        self.assertLess(ids.index("frontend"), ids.index("vcan"))

    def test_platform_required_items_share_one_matrix(self):
        linux = [scenario.id for scenario in regression.required_scenarios("linux")]
        windows = [scenario.id for scenario in regression.required_scenarios("windows")]
        common = {"protocol", "file-formats", "udp-loopback", "device-lock", "cli-daemon"}

        self.assertTrue(common <= set(linux))
        self.assertTrue(common <= set(windows))
        self.assertTrue({"vcan", "can-fd", "socketcand", "frontend"} <= set(linux))
        self.assertNotIn("windows-adapters", linux)
        self.assertIn("windows-adapters", windows)

        ids = [scenario.id for scenario in regression.SCENARIOS]
        self.assertEqual(len(ids), len(set(ids)))
        for scenario in regression.SCENARIOS:
            self.assertTrue(scenario.required_on)
            self.assertTrue(set(scenario.required_on) <= set(regression.PLATFORMS))
            self.assertTrue(scenario.commands)
            self.assertIn(scenario.case_mode, ("tests", "check"))
            for command in scenario.commands:
                self.assertTrue(command.argv)

    def test_dual_platform_hardware_free_targets_use_existing_scenarios(self):
        expected = {
            "cli-daemon": {
                "openape-daemon": {"adapter", "config_tx", "script_intent"},
                "openape-script": {
                    "lifecycle", "sandbox", "isolation", "host_state_guard",
                    "cache_integrity", "host_accounting", "lua_bounds", "wire_bounds",
                    "lua_diagnostics_contract", "worker_isolation_contract",
                },
                "openape-cli": {"assisted", "mcp_resources_prompts", "structured_diagnostics"},
                "openape-desktop-source": {"assisted_queries", "assisted_script", "assisted_lease", "assisted_config",
                                           "assisted_dual", "assisted_formats", "report"},
            },
            "udp-loopback": {
                "openape-sim-ecu": {"deterministic_scenarios"},
            },
        }
        for platform in regression.PLATFORMS:
            scenarios = {
                scenario.id: scenario
                for scenario in regression.required_scenarios(platform)
            }
            for scenario_id, packages in expected.items():
                scenario = scenarios[scenario_id]
                for package, targets in packages.items():
                    selected = selected_test_targets(scenario, package)
                    self.assertTrue(
                        targets <= selected,
                        f"{platform}/{scenario_id}/{package} 缺少 {targets - selected}",
                    )
                for command in scenario.commands:
                    self.assertNotIn("--ignored", command.argv)
                    self.assertNotIn("--skip", command.argv)

    def test_platform_aliases_and_unknown_platform(self):
        self.assertEqual(regression.normalize_platform("linux2"), "linux")
        self.assertEqual(regression.normalize_platform("ubuntu-latest"), "linux")
        self.assertEqual(regression.normalize_platform("win32"), "windows")
        self.assertEqual(regression.normalize_platform("windows-2025"), "windows")
        with self.assertRaises(ValueError):
            regression.normalize_platform("plan9")

    def test_list_json_uses_the_same_matrix(self):
        code, stdout, _ = invoke_main(["list", "--platform", "ubuntu-latest", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(stdout)
        self.assertEqual(list(payload["platforms"]), ["linux"])
        listed = [row["id"] for row in payload["platforms"]["linux"]]
        expected = [
            scenario.id for scenario in regression.required_scenarios("linux")
        ]
        self.assertEqual(listed, expected)
        self.assertTrue(all(row["required"] for row in payload["platforms"]["linux"]))


class OutputParserTests(unittest.TestCase):
    def test_cargo_summaries_are_summed_and_skip_reasons_extracted(self):
        text = "\n".join(
            [
                "running 2 tests",
                "test alpha ... ok",
                "test beta ... ignored, 本机没有 vcan",
                cargo_result(passed=1, ignored=1),
                "\x1b[31mrunning 2 tests\x1b[0m",
                "test gamma ... ok",
                "test delta ... FAILED",
                f"\x1b[31m{cargo_result(passed=1, failed=1)}\x1b[0m",
                "跳过：没有 CAN 通道",
                "SKIP: 外部 fixture 未安装",
            ]
        )
        parsed = regression.parse_test_output(text)
        self.assertTrue(parsed["parsed"])
        self.assertEqual(parsed["case_count"], 4)
        self.assertEqual(
            parsed["counts"],
            {"passed": 2, "failed": 1, "skipped": 1},
        )
        self.assertIn("本机没有 vcan", parsed["skip_reasons"])
        self.assertIn("没有 CAN 通道", parsed["skip_reasons"])
        self.assertIn("外部 fixture 未安装", parsed["skip_reasons"])

    def test_internal_skip_marker_is_not_lost_when_harness_reports_ok(self):
        text = "\n".join(
            [
                "test lambda ... ok",
                cargo_result(passed=1),
                "跳过：本机没有可用的 vcan",
            ]
        )
        parsed = regression.parse_test_output(text)
        self.assertEqual(parsed["counts"], {"passed": 1, "failed": 0, "skipped": 0})
        self.assertEqual(parsed["skip_reasons"], ["本机没有可用的 vcan"])

    def test_unittest_and_unstructured_output(self):
        text = "\n".join(
            [
                "skipped 'test_fixture': 缺 vcan",
                "Ran 5 tests in 0.010s",
                "FAILED (failures=1, errors=1, skipped=1)",
            ]
        )
        parsed = regression.parse_test_output(text)
        self.assertTrue(parsed["parsed"])
        self.assertEqual(parsed["case_count"], 5)
        self.assertEqual(
            parsed["counts"],
            {"passed": 2, "failed": 2, "skipped": 1},
        )
        self.assertEqual(parsed["skip_reasons"], ["缺 vcan"])

        unstructured = regression.parse_test_output("all done")
        self.assertFalse(unstructured["parsed"])
        self.assertEqual(unstructured["case_count"], 0)


class RunScenarioTests(unittest.TestCase):
    def test_cli_daemon_requires_named_passes(self):
        names = sorted(regression.p10_guard.REQUIRED)
        for selected in (names, names[:-1]):
            text = "\n".join([*(f"test {n} ... ok" for n in selected), cargo_result(passed=len(names))])
            case = make_scenario("cli-daemon", [run_python(f"print({text!r})")])
            report = regression.run_scenario(case, "linux", "abc123")
            self.assertEqual(report["status"], "passed" if selected == names else "failed")
            if selected != names:
                self.assertIn(names[-1], report["failure_log"])

    def test_passing_report_contains_contract_fields(self):
        scenario = make_scenario(
            "fake",
            [run_python(f"print({cargo_result(passed=2)!r})")],
        )
        report = regression.run_scenario(scenario, "linux", "abc123")

        self.assertEqual(report["commit"], "abc123")
        self.assertEqual(report["platform"], "linux")
        self.assertEqual(report["case_count"], 2)
        self.assertEqual(
            report["counts"],
            {"passed": 2, "failed": 0, "skipped": 0},
        )
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["failure_log"], "")
        self.assertIsNone(report["skip_reason"])
        for key in ("commit", "platform", "case_count", "failure_log", "skip_reason"):
            self.assertIn(key, report)

    def test_injected_failure_keeps_failure_log(self):
        source = "\n".join(
            [
                f"print({cargo_result(failed=1)!r})",
                "print('assertion boom')",
            ]
        )
        scenario = make_scenario("fake", [run_python(source, exit_code=3)])
        report = regression.run_scenario(scenario, "linux", "abc123")

        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["exit_code"], 3)
        self.assertEqual(report["counts"]["failed"], 1)
        self.assertIn("assertion boom", report["failure_log"])
        self.assertIn("exit 3", report["failure_log"])

    def test_internal_skip_marks_scenario_skipped_with_reason(self):
        source = "\n".join(
            [
                f"print({cargo_result(passed=1)!r})",
                "print('跳过：本机没有可用的 vcan')",
            ]
        )
        scenario = make_scenario("fake", [run_python(source)])
        report = regression.run_scenario(scenario, "linux", "abc123")

        self.assertEqual(report["status"], "skipped")
        self.assertEqual(report["counts"]["passed"], 1)
        self.assertEqual(report["skip_reason"], "本机没有可用的 vcan")

    def test_zero_executed_output_is_explicit(self):
        scenario = make_scenario("fake", [run_python("print('all done')")])
        report = regression.run_scenario(scenario, "linux", "abc123")

        self.assertEqual(report["status"], "zero_executed")
        self.assertEqual(report["case_count"], 0)
        self.assertEqual(report["counts"]["passed"] + report["counts"]["failed"], 0)

    def test_check_mode_and_missing_executable(self):
        passing = make_scenario(
            "check",
            [run_python("print('built')")],
            case_mode="check",
        )
        report = regression.run_scenario(passing, "linux", "abc123")
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["case_count"], 1)

        missing = make_scenario(
            "missing",
            [regression.CommandSpec(("/definitely/not/here/openape",))],
            case_mode="check",
        )
        report = regression.run_scenario(missing, "linux", "abc123")
        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["exit_code"], 127)
        self.assertIn("FileNotFoundError", report["failure_log"])


class AggregateTests(unittest.TestCase):
    def test_complete_reports_pass_with_totals(self):
        reports = complete_reports("linux")
        summary, code = regression.aggregate_reports(reports, ["linux"])

        self.assertEqual(code, 0)
        self.assertEqual(summary["status"], "passed")
        self.assertEqual(summary["commit"], "deadbeef")
        self.assertEqual(summary["platform"], "linux")
        self.assertEqual(summary["case_count"], len(reports))
        self.assertEqual(summary["counts"]["executed"], len(reports))
        self.assertEqual(summary["failures"], [])

    def test_missing_required_report_fails(self):
        reports = complete_reports("linux")
        removed = reports.pop(0)
        summary, code = regression.aggregate_reports(reports, ["linux"])

        self.assertEqual(code, 1)
        missing = [item for item in summary["failures"] if item["code"] == "missing_report"]
        self.assertEqual(len(missing), 1)
        self.assertEqual(missing[0]["scenario"], removed["scenario"])
        record = next(
            item
            for item in summary["scenarios"]
            if item["scenario"] == removed["scenario"]
        )
        self.assertFalse(record["present"])
        self.assertEqual(record["status"], "missing")

    def test_injected_failure_fails_and_preserves_log(self):
        failed = make_report(
            "protocol",
            status="failed",
            passed=0,
            failed=1,
            exit_code=1,
            failure_log="injected failure marker",
        )
        reports = complete_reports("linux", overrides={"protocol": failed})
        summary, code = regression.aggregate_reports(reports, ["linux"])

        self.assertEqual(code, 1)
        item = next(
            failure
            for failure in summary["failures"]
            if failure["code"] == "scenario_failed"
        )
        self.assertEqual(item["scenario"], "protocol")
        self.assertIn("injected failure marker", item["failure_log"])
        record = next(
            scenario
            for scenario in summary["scenarios"]
            if scenario["scenario"] == "protocol"
        )
        self.assertIn("injected failure marker", record["failure_log"])

    def test_required_zero_execution_fails_even_if_status_claims_pass(self):
        zero = make_report(
            "protocol",
            status="passed",
            passed=0,
            failed=0,
            skipped=0,
        )
        reports = complete_reports("linux", overrides={"protocol": zero})
        summary, code = regression.aggregate_reports(reports, ["linux"])

        self.assertEqual(code, 1)
        failures = [item for item in summary["failures"] if item["code"] == "zero_executed"]
        self.assertEqual([item["scenario"] for item in failures], ["protocol"])

    def test_required_skip_fails_and_keeps_reason(self):
        skipped = make_report(
            "protocol",
            status="skipped",
            passed=4,
            skipped=0,
            skip_reason="本机没有可用的 vcan",
        )
        reports = complete_reports("linux", overrides={"protocol": skipped})
        summary, code = regression.aggregate_reports(reports, ["linux"])

        self.assertEqual(code, 1)
        item = next(
            failure
            for failure in summary["failures"]
            if failure["code"] == "skipped"
        )
        self.assertEqual(item["scenario"], "protocol")
        self.assertEqual(item["skip_reason"], "本机没有可用的 vcan")

    def test_commit_duplicate_and_invalid_reports_fail(self):
        mixed = complete_reports("linux")
        mixed[0]["commit"] = "cafebabe"
        summary, code = regression.aggregate_reports(mixed, ["linux"])
        self.assertEqual(code, 1)
        self.assertIn("commit_mismatch", {item["code"] for item in summary["failures"]})

        duplicated = complete_reports("linux")
        duplicated.append(dict(duplicated[0]))
        summary, code = regression.aggregate_reports(duplicated, ["linux"])
        self.assertEqual(code, 1)
        self.assertIn("duplicate_report", {item["code"] for item in summary["failures"]})

        invalid = complete_reports("linux")
        invalid[0] = {"scenario": invalid[0]["scenario"], "status": "passed"}
        summary, code = regression.aggregate_reports(invalid, ["linux"])
        self.assertEqual(code, 1)
        self.assertIn("invalid_report", {item["code"] for item in summary["failures"]})

    def test_multi_platform_failure_still_collects_other_platform(self):
        failed = make_report(
            "protocol",
            "windows",
            status="failed",
            passed=0,
            failed=1,
            exit_code=1,
            failure_log="windows-only failure",
        )
        reports = complete_reports("linux") + complete_reports(
            "windows",
            overrides={"protocol": failed},
        )
        summary, code = regression.aggregate_reports(reports, ["linux", "windows"])

        self.assertEqual(code, 1)
        self.assertEqual(summary["platforms"], ["linux", "windows"])
        linux_protocol = next(
            item
            for item in summary["scenarios"]
            if item["platform"] == "linux" and item["scenario"] == "protocol"
        )
        self.assertEqual(linux_protocol["status"], "passed")
        self.assertEqual(summary["case_count"], len(reports))

    def test_target_platform_scope_ignores_other_platform_reports(self):
        linux_reports = complete_reports("linux", commit="aaaa1111")
        windows_reports = complete_reports("windows", commit="bbbb2222")
        summary, code = regression.aggregate_reports(
            linux_reports + windows_reports,
            ["linux"],
        )

        self.assertEqual(code, 0)
        self.assertEqual(summary["platform"], "linux")
        self.assertEqual(summary["commit"], "aaaa1111")
        self.assertEqual(summary["case_count"], len(linux_reports))
        self.assertTrue(
            all(item["platform"] == "linux" for item in summary["scenarios"])
        )

    def test_expected_commit_is_enforced(self):
        reports = complete_reports("linux", commit="deadbeef")
        summary, code = regression.aggregate_reports(
            reports,
            ["linux"],
            expected_commit="cafebabe",
        )
        self.assertEqual(code, 1)
        self.assertTrue(
            any(item["code"] == "commit_mismatch" for item in summary["failures"])
        )


class CliTests(unittest.TestCase):
    def test_full_run_collects_all_reports_after_a_failure(self):
        failed = make_scenario(
            "bad",
            [
                run_python(
                    "\n".join(
                        [
                            f"print({cargo_result(failed=1)!r})",
                            "print('boom')",
                        ]
                    ),
                    exit_code=3,
                )
            ],
        )
        passed = make_scenario(
            "good",
            [run_python(f"print({cargo_result(passed=2)!r})")],
        )

        with tempfile.TemporaryDirectory() as directory:
            report_dir = Path(directory)
            with patch.object(regression, "SCENARIOS", (failed, passed)), patch.object(
                regression,
                "git_commit",
                return_value="abc123",
            ):
                code, stdout, _ = invoke_main(
                    ["run", "--platform", "linux", "--report-dir", str(report_dir)]
                )

            self.assertEqual(code, 1)
            self.assertTrue((report_dir / "bad.json").is_file())
            self.assertTrue((report_dir / "good.json").is_file())
            self.assertTrue((report_dir / regression.SUMMARY_FILENAME).is_file())

            bad_report = json.loads((report_dir / "bad.json").read_text(encoding="utf-8"))
            good_report = json.loads((report_dir / "good.json").read_text(encoding="utf-8"))
            summary = json.loads(
                (report_dir / regression.SUMMARY_FILENAME).read_text(encoding="utf-8")
            )
            self.assertEqual(bad_report["commit"], "abc123")
            self.assertEqual(bad_report["platform"], "linux")
            self.assertIn("boom", bad_report["failure_log"])
            self.assertEqual(good_report["status"], "passed")
            self.assertEqual(summary["case_count"], 3)
            self.assertEqual(summary["status"], "failed")
            self.assertIn("scenario_failed", {item["code"] for item in summary["failures"]})
            self.assertEqual(json.loads(stdout)["status"], "failed")

    def test_passing_run_then_cli_aggregate_ignores_summary_json(self):
        passed = make_scenario(
            "only",
            [run_python(f"print({cargo_result(passed=2)!r})")],
        )
        with tempfile.TemporaryDirectory() as directory:
            report_dir = Path(directory)
            output = report_dir / "aggregate.json"
            with patch.object(regression, "SCENARIOS", (passed,)), patch.object(
                regression,
                "git_commit",
                return_value="abc123",
            ):
                run_code, _, _ = invoke_main(
                    ["run", "--platform", "linux", "--report-dir", str(report_dir)]
                )
                aggregate_code, stdout, _ = invoke_main(
                    [
                        "aggregate",
                        "--platform",
                        "linux",
                        "--report-dir",
                        str(report_dir),
                        "--output",
                        str(output),
                        "--expected-commit",
                        "abc123",
                    ]
                )

            self.assertEqual(run_code, 0)
            self.assertEqual(aggregate_code, 0)
            written = json.loads(output.read_text(encoding="utf-8"))
            printed = json.loads(stdout)
            self.assertEqual(written["status"], "passed")
            self.assertEqual(printed["case_count"], 2)
            self.assertEqual(written["failures"], [])

    def test_explicit_scenario_only_writes_its_report(self):
        first = make_scenario(
            "first",
            [run_python(f"print({cargo_result(passed=1)!r})")],
        )
        second = make_scenario(
            "second",
            [run_python(f"print({cargo_result(passed=1)!r})")],
        )
        with tempfile.TemporaryDirectory() as directory:
            report_dir = Path(directory)
            with patch.object(regression, "SCENARIOS", (first, second)), patch.object(
                regression,
                "git_commit",
                return_value="abc123",
            ):
                code, _, _ = invoke_main(
                    [
                        "run",
                        "--platform",
                        "linux",
                        "--scenario",
                        "second",
                        "--report-dir",
                        str(report_dir),
                    ]
                )

            self.assertEqual(code, 0)
            self.assertFalse((report_dir / "first.json").exists())
            self.assertTrue((report_dir / "second.json").is_file())
            self.assertFalse((report_dir / regression.SUMMARY_FILENAME).exists())

    def test_cli_aggregate_missing_report_fails_and_writes_summary(self):
        reports = complete_reports("linux")
        reports = [report for report in reports if report["scenario"] != "frontend"]
        with tempfile.TemporaryDirectory() as directory:
            report_dir = Path(directory)
            for report in reports:
                (report_dir / f"{report['scenario']}.json").write_text(
                    json.dumps(report),
                    encoding="utf-8",
                )
            output = report_dir / "summary.json"
            code, stdout, _ = invoke_main(
                [
                    "aggregate",
                    "--platform",
                    "linux",
                    "--report-dir",
                    str(report_dir),
                    "--output",
                    str(output),
                ]
            )

            self.assertEqual(code, 1)
            summary = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(summary["status"], "failed")
            self.assertIn(
                "missing_report",
                {item["code"] for item in summary["failures"]},
            )
            self.assertEqual(json.loads(stdout)["status"], "failed")


if __name__ == "__main__":
    unittest.main()
