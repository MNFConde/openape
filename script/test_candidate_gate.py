"""candidate_gate.py 的纯标准库测试。"""

from __future__ import annotations

import hashlib
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

import candidate_gate as gate
import diagnostics
import package_release as release
import regression

ROOT = Path(__file__).resolve().parents[1]


def regression_reports(commit: str) -> list[dict[str, object]]:
    reports = []
    for platform in gate.PLATFORMS:
        for scenario in regression.required_scenarios(platform):
            reports.append(
                {
                    "schema_version": 1,
                    "kind": "regression-scenario",
                    "scenario": scenario.id,
                    "requirement": scenario.requirement,
                    "commit": commit,
                    "platform": platform,
                    "status": "passed",
                    "case_count": 1,
                    "counts": {"passed": 1, "failed": 0, "skipped": 0},
                    "exit_code": 0,
                    "failure_log": "",
                    "skip_reason": None,
                }
            )
    return reports


def resource_rows():
    return [{"elapsed_seconds": i * 30, "phase": "periodic",
             "test": {"rss_bytes": 123456, "handles": 8},
             "daemon": {"rss_bytes": 123456, "handles": 8}} for i in range(961)]


def evidence(name: str) -> list[dict[str, object]]:
    return [{"report": f"{name}.json", "sha256": "0" * 64}]


def check_report(
    name: str,
    commit: str,
    platform: str,
    requirement: str,
    **fields: object,
) -> dict[str, object]:
    return {
        "schema_version": 1,
        "kind": "candidate-check",
        "check": name,
        "commit": commit,
        "platform": platform,
        "status": "passed",
        "requirement": requirement,
        "evidence": evidence(f"{name}-{platform}"),
        **fields,
    }


def failure_codes(report: dict[str, object]) -> set[object]:
    failures = report["failures"]
    assert isinstance(failures, list)
    return {item["code"] for item in failures}


class CandidateGateTests(unittest.TestCase):
    def setUp(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / "tmp", prefix="candidate-gate-")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.commit = "abc1234" + "0" * 33
        self.packages = {platform: self.make_package(platform) for platform in gate.PLATFORMS}
        self.manifest_hashes = {
            platform: self.sha256(path / "SHA256SUMS")
            for platform, path in self.packages.items()
        }

        self.make_diagnostics(self.base)

    def make_diagnostics(self, base):
        for platform in gate.PLATFORMS:
            tests = base / ("tests-" + platform)
            tests.mkdir()
            (tests / "build.json").write_text(json.dumps(dict(commit=self.commit, platform=platform)))
            for target in diagnostics.TARGETS:
                (tests / diagnostics.executable(platform, target)).write_bytes(target.encode())
            cases = diagnostics.plan(base, platform, self.commit, self.manifest_hashes[platform])
            directory = base / ("diagnostics-" + platform)
            directory.mkdir()
            (directory / "plan.json").write_text(json.dumps(cases))
            for row in cases:
                path = directory / row["attachment"]
                lines = [
                    "running 1 test",
                    f"test {row['expected']} ... ok",
                ]
                if row["expected"] in diagnostics.RECOVERY:
                    observed = diagnostics.RECOVERY[row["expected"]]
                    lines.append("OPENAPE_RECOVERY " + json.dumps(observed))
                lines.append(
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                )
                path.write_text("\n".join(lines) + "\n")
                if row["target"] == diagnostics.GUIDE:
                    trace = [[1, "dto", 0], [2, "slow_consumer", 3], [5, "dto", 0], [6, "dto", 0]]
                    path.write_bytes(json.dumps(dict(diagnostics.SUMMARY, deliveries=trace),
                                                sort_keys=True).encode())
                row["observed"] = diagnostics.observed_evidence(
                    row, path.read_text(encoding="utf8"))
                guide = row["target"] == diagnostics.GUIDE
                ports = [43123] if row["target"] == "runtime_e2e" else []
                row["cleanup_receipt"] = diagnostics.cleanup_receipt(
                    diagnostics.GUIDE_SCOPE if guide else diagnostics.TEST_SCOPE,
                    0, descendants=None if guide else 0, locks=int(guide),
                    listeners=3 if guide else len(ports), ports=None if guide else ports,
                )
                if not guide:
                    with path.open("ab") as output:
                        output.write((diagnostics.resource_record(row["cleanup_receipt"]) + "\n").encode())
                row.update(status="passed", elapsed=1, exit_code=0,
                           sha256=self.sha256(path))
                row["cleanup_receipt"].update(case_id=row["case_id"], attachment_sha256=row["sha256"])
            (directory / "results.json").write_text(json.dumps(cases))
            for stage in ("software", "combined"):
                diagnostics._write_stage(directory, cases, stage)

    def test_diagnostics_reject_bad_identity_missing_and_untrusted_evidence(self):
        data = self.manifest()
        directory = self.base / "diagnostics-linux"
        results = directory / "results.json"
        original = results.read_text()
        for changes in (dict(elapsed=float("nan")), dict(attachment="../outside"),
                        dict(platform="windows"), dict(simulation="vendor"), dict(input_sha256="0" * 64),
                        dict(manifest_sha256="1" * 64), dict(status="skipped"),
                        dict(commit="2" * 40), dict(exit_code=1)):
            with self.subTest(changes=changes):
                rows = json.loads(original)
                rows[0].update(changes)
                results.write_text(json.dumps(rows))
                report, code = gate.evaluate(data, base_dir=self.base)
                self.assertEqual(code, 1)
                self.assertIn("invalid_diagnostics", [f["code"] for f in report["failures"]])
        rows = json.loads(original)
        for changed in (rows[:-1], [rows[1], *rows[1:]]):
            results.write_text(json.dumps(changed))
            self.assertEqual(gate.evaluate(data, base_dir=self.base)[1], 1)
        path = directory / rows[0]["attachment"]
        path.write_text("passed")
        rows[0]["sha256"] = self.sha256(path)
        results.write_text(json.dumps(rows))
        self.assertEqual(gate.evaluate(data, base_dir=self.base)[1], 1)

    def test_diagnostics_reject_tampered_recovery_observation(self):
        data = self.manifest()
        directory = self.base / "diagnostics-linux"
        results = directory / "results.json"
        rows = json.loads(results.read_text())
        row = next(
            row for row in rows
            if row["expected"] in diagnostics.RECOVERY
            and "restored" in diagnostics.RECOVERY[row["expected"]]
        )
        path = directory / row["attachment"]
        observed = dict(row["observed"])
        if isinstance(observed["restored"], bool):
            observed["restored"] = not observed["restored"]
        else:
            observed["restored"] = "tampered"
        lines = path.read_text(encoding="utf-8").splitlines()
        for index, line in enumerate(lines):
            if line.startswith("OPENAPE_RECOVERY "):
                lines[index] = "OPENAPE_RECOVERY " + json.dumps(observed)
                break
        else:
            self.fail("恢复用例缺少 OPENAPE_RECOVERY 日志行")
        path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        row["observed"] = observed
        row["sha256"] = self.sha256(path)
        results.write_text(json.dumps(rows))

        report, code = gate.evaluate(data, base_dir=self.base)
        self.assertEqual(code, 1)
        self.assertIn("invalid_diagnostics", failure_codes(report))

    @staticmethod
    def sha256(path: Path) -> str:
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def make_package(self, platform: str) -> Path:
        binaries = self.base / f"bin-{platform}"
        binaries.mkdir()
        for name in release.BINARIES[platform]:
            path = binaries / name
            path.write_bytes(name.encode())
            path.chmod(0o755)
        ui = self.base / "ui"
        ui.mkdir(exist_ok=True)
        (ui / "index.html").write_text("ok", encoding="utf-8")
        output = self.base / f"openape-{platform}"
        with (
            mock.patch.object(release, "UI_SOURCE", ui),
            mock.patch.object(release, "_workspace_version", return_value="0.4.0"),
            mock.patch.object(release, "_commit", return_value=self.commit),
        ):
            release.create_package(binaries, output, platform, smoke=False)
        return output

    def manifest(self) -> dict[str, object]:
        long_test = [
            check_report(
                "long-test",
                self.commit,
                platform,
                "M8-01 双平台夜间稳定性",
                duration_seconds=28800,
                reconnects=100,
                dropped=0,
                resource_passed=True,
                reopened=True,
            )
            for platform in gate.PLATFORMS
        ]
        installation = [
            check_report(
                "installation",
                self.commit,
                platform,
                "M8-03 双平台安装验收",
                manifest_sha256=self.manifest_hashes[platform],
                release_type="release",
                installed=True,
                uninstall_preserved_data=True,
            )
            for platform in gate.PLATFORMS
        ]
        def proof(name, data):
            path = self.base / name
            path.write_bytes(data)
            return {"report": name, "sha256": self.sha256(path)}

        for item in long_test:
            item["evidence"] = [
                proof(kind + item["platform"] + ".json",
                      json.dumps(dict(item, kind=kind, mode="threshold",
                                     manifest_sha256=self.manifest_hashes[item["platform"]],
                                     daemon_child_verified=True, daemon_identity_consistent=True,
                                     daemon_leftover=False, resource_samples=resource_rows(),
                                     thresholds={"max_rss_growth_bytes": 134217728, "max_handle_growth": 8},
                                     test="one_hundred_demo_reconnects_close_the_previous_stream",
                                     output="1 passed; 0 failed")).encode())
                for kind in ("stability-soak", "reconnect")
            ]
        for item in installation:
            item["evidence"] = [
                dict(kind="local-smoke", commit=self.commit, platform=item["platform"],
                     demo="passed", replay="passed", isolated_uninstall_preserved_data=True),
                dict(kind="package-manifest", sha256=item["manifest_sha256"]),
            ]
        return {
            "schema_version": 1,
            "kind": "candidate-manifest",
            "jobs": {name: "success" for name in gate.REQUIRED_JOBS},
            "commit": self.commit,
            "regression_reports": regression_reports(self.commit),
            "golden_report": {
                "schema_version": 1,
                "commit": self.commit,
                "ok": True,
                "expected_count": 10,
                "actual_count": 10,
                "differences": [],
            },
            "checks": {
                "long-test": long_test,
                "installation": installation,
                "desktop": check_report(
                    "desktop",
                    self.commit,
                    "windows",
                    "M7-02 Windows 桌面自动化",
                    automation="desktop-smoke.ps1",
                    manifest_sha256=self.manifest_hashes["windows"],
                    evidence=[proof("smoke.log", b"Result=PASS"),
                              proof("smoke.workspace-offline.png", b"\x89PNG\r\n\x1a\n")],
                ),
            },
            "packages": {
                platform: str(path) for platform, path in self.packages.items()
            },
            "known_limitations": [
                {"id": "hardware", "summary": "真机验收移至 M10"}
            ],
            "m10_checklist": [
                {"id": "M10-01", "item": "真机通信与格式"},
                {"id": "M10-04", "item": "交付确认"},
            ],
        }

    def test_aggregates_evidence_requirements_checksums_and_facts(self):
        manifest = self.manifest()
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 0, report["failures"])
        self.assertTrue(report["eligible_for_m10"])
        self.assertEqual(report["checks"]["desktop"]["platforms"], ["windows"])
        self.assertEqual(
            [item["platform"] for item in report["checks"]["long-test"]["reports"]],
            ["linux", "windows"],
        )
        requirements = {item["requirement"]: item for item in report["requirements"]}
        for name in ("M7-02 Windows 桌面自动化", "M8-01 双平台夜间稳定性", "M8-04"):
            self.assertEqual(requirements[name]["status"], "covered")
        self.assertEqual({item["platform"] for item in report["packages"]}, {"linux", "windows"})
        self.assertTrue(all(len(item["sha256"]) == 64 for item in report["artifacts"]))
        self.assertEqual(report["known_limitations"], manifest["known_limitations"])
        self.assertEqual(report["m10_checklist"], manifest["m10_checklist"])

    def test_recomputes_resource_growth_even_when_status_is_green(self):
        rows = resource_rows()
        self.assertTrue(gate._resource_series_passes(rows))
        rows[300]["daemon"]["handles"] += 9
        self.assertFalse(gate._resource_series_passes(rows))
        self.assertFalse(gate._resource_series_passes([{}] * 961))

    def test_corrupt_or_missing_raw_evidence_blocks_release(self):
        for name in ("smoke.log", "stability-soaklinux.json", "reconnectwindows.json"):
            manifest = self.manifest()
            (self.base / name).write_bytes(b"tampered")
            report, code = gate.evaluate(manifest, base_dir=self.base)
            self.assertEqual(code, 1)
            self.assertIn("missing_evidence", failure_codes(report))

    def test_direct_manifest_cannot_bypass_required_ci(self):
        manifest = self.manifest()
        for status in ("skipped", "cancelled", "failure", None):
            manifest["jobs"]["endurance"] = status
            report, code = gate.evaluate(manifest, base_dir=self.base)
            self.assertEqual(code, 1)
            self.assertFalse(report["eligible_for_m10"])
            self.assertIn("required_jobs", failure_codes(report))

    def test_local_evidence_only_replaces_special_runners(self):
        data = self.manifest()
        data["execution"] = "local-dual"
        del data["jobs"]["endurance"]
        data["jobs"]["candidate-desktop"] = "skipped"

        def check():
            return gate.evaluate(data, base_dir=self.base, expected_commit=self.commit)

        report, code = check()
        self.assertEqual(code, 0, report["failures"])
        self.assertEqual(report["execution"], "local-dual")
        self.assertNotIn("endurance", report["jobs"])
        self.assertEqual(gate.evaluate(data, base_dir=self.base)[1], 1)
        for job in ("lint", "endurance", "candidate-desktop"):
            previous = data["jobs"].get(job, "skipped")
            data["jobs"][job] = "failure"
            self.assertIn("required_jobs", failure_codes(check()[0]))
            data["jobs"][job] = previous
        for name in ("desktop", "long-test"):
            saved = data["checks"].pop(name)
            self.assertEqual(check()[1], 1)
            data["checks"][name] = saved

    def test_missing_desktop_and_platform_reports_fail(self):
        manifest = self.manifest()
        del manifest["checks"]["desktop"]  # type: ignore[attr-defined]
        manifest["checks"]["long-test"] = manifest["checks"]["long-test"][:1]  # type: ignore[index]
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 1)
        codes = failure_codes(report)
        self.assertIn("missing_check", codes)
        self.assertIn("missing_platform", codes)

    def test_passed_without_evidence_and_wrong_check_name_fail(self):
        for check, index in (("long-test", 0), ("installation", 1), ("desktop", None)):
            with self.subTest(check=check):
                manifest = self.manifest()
                value = manifest["checks"][check]
                if index is None:
                    value["evidence"] = []
                else:
                    value[index]["evidence"] = []
                report, code = gate.evaluate(manifest, base_dir=self.base)
                self.assertEqual(code, 1)
                self.assertIn("missing_evidence", failure_codes(report))
        manifest = self.manifest()
        manifest["checks"]["desktop"]["check"] = "installation"  # type: ignore[index]
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 1)
        self.assertIn("check_mismatch", failure_codes(report))

    def test_golden_must_carry_matching_commit(self):
        for value, expected in ((None, "missing_commit"), ("deadbee", "commit_mismatch")):
            with self.subTest(value=value):
                manifest = self.manifest()
                if value is None:
                    del manifest["golden_report"]["commit"]  # type: ignore[index]
                else:
                    manifest["golden_report"]["commit"] = value  # type: ignore[index]
                report, code = gate.evaluate(manifest, base_dir=self.base)
                self.assertEqual(code, 1)
                self.assertIn(expected, failure_codes(report))

    def test_each_long_test_report_enforces_all_measurements(self):
        cases = (
            ("duration_seconds", 28799, "long_test_duration"),
            ("reconnects", 99, "long_test_reconnects"),
            ("dropped", 1, "long_test_dropped"),
            ("resource_passed", False, "long_test_resource"),
            ("reopened", False, "long_test_reopened"),
            ("commit", "deadbee", "commit_mismatch"),
        )
        for index in range(2):
            for field, value, expected in cases:
                with self.subTest(platform=index, field=field):
                    manifest = self.manifest()
                    manifest["checks"]["long-test"][index][field] = value  # type: ignore[index]
                    report, code = gate.evaluate(manifest, base_dir=self.base)
                    self.assertEqual(code, 1)
                    self.assertIn(expected, failure_codes(report))

    def test_each_installation_report_requires_actual_checksums_and_evidence(self):
        cases = (
            ("manifest_sha256", "0" * 64, "manifest_sha256_mismatch"),
            ("release_type", "debug", "invalid_release_type"),
            ("installed", False, "missing_installation_evidence"),
            ("uninstall_preserved_data", False, "missing_installation_evidence"),
            ("evidence", [], "missing_evidence"),
        )
        for index in range(2):
            for field, value, expected in cases:
                with self.subTest(platform=index, field=field):
                    manifest = self.manifest()
                    manifest["checks"]["installation"][index][field] = value  # type: ignore[index]
                    report, code = gate.evaluate(manifest, base_dir=self.base)
                    self.assertEqual(code, 1)
                    self.assertIn(expected, failure_codes(report))

    def test_package_tampering_and_missing_platform_fail(self):
        manifest = self.manifest()
        (self.packages["linux"] / "openape").write_bytes(b"tampered")
        del manifest["packages"]["windows"]  # type: ignore[index]
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 1)
        codes = failure_codes(report)
        self.assertIn("invalid_artifact", codes)
        self.assertIn("missing_artifact", codes)

    def test_failed_golden_regression_and_requirement_coverage_fail(self):
        manifest = self.manifest()
        manifest["golden_report"]["differences"] = [{"kind": "changed"}]  # type: ignore[index]
        manifest["regression_reports"][0]["status"] = "failed"  # type: ignore[index]
        manifest["regression_reports"][0]["exit_code"] = 1  # type: ignore[index]
        manifest["regression_reports"][0]["counts"] = {  # type: ignore[index]
            "passed": 0,
            "failed": 1,
            "skipped": 0,
        }
        manifest["regression_reports"][0]["failure_log"] = "boom"  # type: ignore[index]
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 1)
        codes = failure_codes(report)
        self.assertIn("golden_failed", codes)
        self.assertIn("scenario_failed", codes)
        self.assertIn("incomplete_requirement_coverage", codes)
        requirements = {item["requirement"]: item for item in report["requirements"]}
        self.assertEqual(requirements["M8-04"]["status"], "incomplete")

    def test_missing_known_limitations_and_empty_m10_checklist_fail(self):
        manifest = self.manifest()
        del manifest["known_limitations"]
        manifest["m10_checklist"] = []
        report, code = gate.evaluate(manifest, base_dir=self.base)
        self.assertEqual(code, 1)
        codes = failure_codes(report)
        self.assertIn("missing_known_limitations", codes)
        self.assertIn("missing_m10_checklist", codes)

    def test_paths_are_relative_to_manifest_and_cli_writes_summary(self):
        manifest_dir = self.base / "candidate"
        manifest_dir.mkdir()
        self.make_diagnostics(manifest_dir)
        regression_dir = manifest_dir / "regression"
        regression_dir.mkdir()
        for index, report in enumerate(regression_reports(self.commit)):
            (regression_dir / f"{index}.json").write_text(
                json.dumps(report), encoding="utf-8"
            )
        manifest = self.manifest()
        for record in [*manifest["checks"]["long-test"], manifest["checks"]["desktop"]]:
            for item in record["evidence"]:
                (manifest_dir / item["report"]).write_bytes((self.base / item["report"]).read_bytes())
        manifest["regression_reports"] = ["regression"]
        golden = manifest["golden_report"]
        manifest["golden_report"] = "golden.json"
        manifest_dir.joinpath("golden.json").write_text(
            json.dumps(golden), encoding="utf-8"
        )
        raw_checks = manifest["checks"]
        assert isinstance(raw_checks, dict)
        for name, value in raw_checks.items():
            records = value if isinstance(value, list) else [value]
            paths = []
            for index, record in enumerate(records):
                path = manifest_dir / f"{name}-{index}.json"
                path.write_text(json.dumps(record), encoding="utf-8")
                paths.append(path.name)
            raw_checks[name] = paths if isinstance(value, list) else paths[0]
        manifest["known_limitations"] = "limitations.json"
        manifest_dir.joinpath("limitations.json").write_text(
            json.dumps({"known_limitations": [{"id": "hardware"}]}),
            encoding="utf-8",
        )
        manifest_path = manifest_dir / "manifest.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        output = manifest_dir / "summary.json"
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            code = gate.main(["--manifest", str(manifest_path), "--output", str(output)])
        self.assertEqual(code, 0)
        saved = json.loads(output.read_text(encoding="utf-8"))
        self.assertEqual(saved, json.loads(stdout.getvalue()))
        self.assertEqual(saved["known_limitations"], [{"id": "hardware"}])


if __name__ == "__main__":
    unittest.main()
