"""diagnostics.py 的纯标准库测试。"""

from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch

import diagnostics


ROOT = Path(__file__).resolve().parents[1]
RELEASE_CRATES = ("daemon", "session", "script", "desktop-source")
ORIGINAL = "a" * 64
CHANGED = "b" * 64
OTHER = "c" * 64

SECRETS = (
    "secret-instance-id",
    "secret-config-toml",
    "secret-message",
    "secret-next-action",
    "secret-source-id",
    "secret-origin",
)


def receipts() -> list[dict[str, object]]:
    return [
        {
            "request_id": 1,
            "status": "ok",
            "result": {
                "instance_id": SECRETS[0],
                "versions": [1],
            },
        },
        {
            "request_id": 2,
            "status": "ok",
            "result": {
                "config_revision": 0,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 3,
            "status": "ok",
            "result": {
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "origins": [SECRETS[5]],
                "valid": True,
            },
        },
        {
            "request_id": 4,
            "status": "error",
            "code": "probe_unavailable",
            "message": SECRETS[2],
            "next_action": SECRETS[3],
            "result": {
                "message": SECRETS[2],
                "ok": False,
            },
        },
        {
            "request_id": 5,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 1,
                    "digest": CHANGED,
                    "toml": SECRETS[1],
                },
                "digest": CHANGED,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-apply",
                "revision": 1,
            },
        },
        {
            "request_id": 6,
            "status": "ok",
            "result": {
                "config_revision": 1,
                "digest": CHANGED,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 7,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 2,
                    "digest": ORIGINAL,
                    "toml": SECRETS[1],
                },
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-restore",
                "revision": 2,
            },
        },
        {
            "request_id": 8,
            "status": "ok",
            "result": {
                "config_revision": 2,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 9,
            "status": "ok",
            "result": "exit",
        },
    ]


class RedactTests(unittest.TestCase):
    def test_returns_whitelisted_summary_without_sensitive_fields(self):
        report = diagnostics.redact(receipts())

        self.assertEqual(
            report,
            {
                "request_ids": list(range(1, 10)),
                "revisions": [0, 1, 2],
                "probe": "probe_unavailable",
                "restored": True,
            },
        )
        encoded = json.dumps(report, ensure_ascii=False)
        for secret in SECRETS:
            self.assertNotIn(secret, encoded)

    def test_rejects_wrong_request_id(self):
        rows = receipts()
        rows[4]["request_id"] = 6
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_wrong_probe_code(self):
        rows = receipts()
        rows[3]["code"] = "probe_ok"
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_rollback_digest_mismatch(self):
        rows = receipts()
        rollback = rows[6]["result"]
        self.assertIsInstance(rollback, dict)
        rollback["digest"] = OTHER
        rollback["config"]["digest"] = OTHER
        rows[7]["result"]["digest"] = OTHER
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_uncommitted_apply(self):
        rows = receipts()
        rows[4]["result"]["committed"] = False
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_missing_exit(self):
        rows = copy.deepcopy(receipts())
        rows.pop()
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)


def function_attributes(source: str, name: str) -> str:
    pattern = re.compile(
        rf"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+{re.escape(name)}\s*\(",
        re.MULTILINE,
    )
    matches = list(pattern.finditer(source))
    if len(matches) != 1:
        raise AssertionError(f"{name} 定义数量为 {len(matches)}")
    lines = source[:matches[0].start()].splitlines()
    if not lines:
        return ""
    blocks: list[str] = []
    cursor = len(lines) - 1
    while cursor >= 0:
        stripped = lines[cursor].strip()
        if not stripped or stripped.startswith("//"):
            cursor -= 1
            continue
        if not (stripped.startswith("#[") or stripped.endswith("]")):
            break
        end = cursor
        depth = 0
        start = end
        while start >= 0:
            text = lines[start]
            depth += text.count("[") - text.count("]")
            if text.lstrip().startswith("#[") and depth == 0:
                break
            start -= 1
        if start < 0 or not lines[start].lstrip().startswith("#["):
            break
        blocks.append("\n".join(lines[start:end + 1]))
        cursor = start - 1
    return "\n".join(reversed(blocks))


class CatalogTests(unittest.TestCase):
    def test_cases_are_unique_and_targets_are_sorted(self):
        self.assertEqual(diagnostics.CASES, tuple(dict.fromkeys(diagnostics.CASES)))
        self.assertEqual(
            diagnostics.TARGETS,
            sorted({target for _, target, _ in diagnostics.CASES}),
        )

    def test_required_m9_expansion_cases_are_present(self):
        cases = {(target, name) for _, target, name in diagnostics.CASES}
        expected = {
            ("script_intent", "rejections_never_touch_the_device"),
            ("script_intent", "accepted_intent_goes_through_the_write_entry_and_leaves_audit"),
            ("script_intent", "unknown_device_outcome_is_unconfirmed_and_not_replayed"),
            ("vectors", "compile_error_carries_phase_code_and_location"),
            ("vectors", "wire_roundtrip_and_rejections"),
            ("isolation", "infinite_loop_is_killed_and_host_continues"),
            ("isolation", "memory_exhaustion_is_a_contained_error"),
            ("isolation", "compile_failure_stays_local"),
            ("isolation", "state_and_engine_survive_a_worker_kill"),
            ("sandbox", "escape_attempts_all_fail_without_side_effects"),
            ("lifecycle", "corrupted_artifact_is_recompiled_and_never_executed"),
            ("mixed", "one_log_one_clock_and_one_catalog"),
            ("recording", "missing_file_is_not_found"),
        }
        self.assertTrue(expected <= cases, expected - cases)

    def test_every_target_exists_in_prepared_crates(self):
        for target in diagnostics.TARGETS:
            matches = [
                crate for crate in RELEASE_CRATES
                if (ROOT / "crates" / crate / "tests" / f"{target}.rs").is_file()
            ]
            self.assertEqual(len(matches), 1, f"{target}: {matches}")

    def test_every_case_is_unignored_and_portable(self):
        for _, target, name in diagnostics.CASES:
            (crate,) = [
                crate for crate in RELEASE_CRATES
                if (ROOT / "crates" / crate / "tests" / f"{target}.rs").is_file()
            ]
            source = (ROOT / "crates" / crate / "tests" / f"{target}.rs").read_text(encoding="utf8")
            attributes = function_attributes(source, name)
            self.assertRegex(attributes, r"#\[(?:tokio::)?test\b", f"{target}::{name}")
            self.assertNotIn("#[ignore", attributes, f"{target}::{name}")
            self.assertNotIn("#[cfg", attributes, f"{target}::{name}")


class PlanTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.commit = "a" * 40
        self.platform = "linux"
        tests = self.root / ("tests-" + self.platform)
        tests.mkdir()
        (tests / "build.json").write_text(json.dumps(dict(commit=self.commit, platform=self.platform)))
        for target in diagnostics.TARGETS:
            (tests / diagnostics.executable(self.platform, target)).write_bytes(target.encode())

    def test_plan_marks_expanded_targets_and_execution_conditions(self):
        package_hash = "f" * 64
        rows = diagnostics.plan(self.root, self.platform, self.commit, package_hash)
        self.assertEqual(len(rows), len(diagnostics.CASES) + 1)
        by_key = {(row["target"], row["expected"]): row for row in rows}
        for step, target, name in diagnostics.CASES:
            row = by_key[(target, name)]
            self.assertEqual(row["case_id"], f"{step}/{target}/{name}/{self.platform}")
            self.assertEqual(row["layer"], "package" if target == "runtime_e2e" else "integration")
            self.assertEqual(row["attachment"], f"{target}-{name}.log")
            self.assertEqual(row["manifest_sha256"], package_hash)
            self.assertEqual(
                row["input_sha256"],
                hashlib.sha256(target.encode()).hexdigest(),
            )
        self.assertEqual(
            by_key[("script_intent", "rejections_never_touch_the_device")]["simulation"],
            "udp-sim-ecu",
        )
        self.assertEqual(
            by_key[("mixed", "one_log_one_clock_and_one_catalog")]["simulation"],
            "replay",
        )
        self.assertEqual(
            by_key[("recording", "missing_file_is_not_found")]["simulation"],
            "software",
        )
        guide = by_key[(diagnostics.GUIDE, "guide_and_reacquire")]
        self.assertEqual(guide["layer"], "package")
        self.assertEqual(guide["simulation"], "software")
        self.assertEqual(guide["input_sha256"], package_hash)


class RunTests(unittest.TestCase):
    def test_run_injects_package_daemon_and_script_worker(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            cases = [{
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
            }]
            with (
                patch.object(diagnostics, "plan", return_value=cases),
                patch.object(diagnostics, "verify", return_value=1),
                patch.object(diagnostics.subprocess, "run") as run,
            ):
                self.assertEqual(diagnostics.run(root, "linux", "a" * 40), 1)
            env = run.call_args.kwargs["env"]
            self.assertEqual(env["OPENAPE_TEST_DAEMON"], str(package / "openaped"))
            self.assertEqual(
                env["OPENAPE_TEST_WORKER"],
                str(package / "openape-script-worker"),
            )


if __name__ == "__main__":
    unittest.main()
