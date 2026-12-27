"""diagnostics.py 的纯标准库测试。"""

from __future__ import annotations

import copy
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tempfile
from types import SimpleNamespace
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
        self.assertEqual(
            len({f"{step}/{target}/{name}" for step, target, name in diagnostics.CASES}),
            len(diagnostics.CASES),
        )
        self.assertEqual(
            len({f"{target}-{name}.log" for _, target, name in diagnostics.CASES}),
            len(diagnostics.CASES),
        )
        self.assertEqual(len({name for _, _, name in diagnostics.CASES}), len(diagnostics.CASES))
        self.assertTrue(set(diagnostics.RECOVERY) <= {name for _, _, name in diagnostics.CASES})
        self.assertNotIn(diagnostics.GUIDE, diagnostics.TARGETS)
        self.assertEqual(len(diagnostics.GUIDE_OPS), len(diagnostics.SUMMARY["request_ids"]))

    def test_packaged_guide_commands_match_frozen_operations(self):
        source = (ROOT / "crates" / "cli" / "SKILL.md").read_text(encoding="utf8")
        commands = diagnostics.guide_commands(source)
        self.assertEqual(len(commands), len(diagnostics.GUIDE_OPS))
        self.assertEqual(
            [json.loads(line)["op"] for line in commands],
            list(diagnostics.GUIDE_OPS),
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

    def test_fixture_digest_tracks_matching_test_binary(self):
        before = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        target = "demo"
        other = "transaction"
        binary = self.root / ("tests-" + self.platform) / diagnostics.executable(self.platform, target)
        binary.write_bytes(b"changed-fixture")
        after = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        before_rows = {(row["target"], row["expected"]): row for row in before}
        after_rows = {(row["target"], row["expected"]): row for row in after}
        for key, row in before_rows.items():
            if key[0] == target:
                self.assertEqual(
                    after_rows[key]["input_sha256"],
                    hashlib.sha256(b"changed-fixture").hexdigest(),
                )
                self.assertNotEqual(after_rows[key]["input_sha256"], row["input_sha256"])
                self.assertEqual(after_rows[key]["expected"], key[1])
                self.assertIn(f"-{key[1]}.log", after_rows[key]["attachment"])
            elif key[0] == other:
                self.assertEqual(after_rows[key], row)

    def test_plan_rejects_wrong_build_missing_or_symlinked_fixture(self):
        build = self.root / ("tests-" + self.platform) / "build.json"
        original = build.read_bytes()
        build.write_text(json.dumps(dict(commit="b" * 40, platform=self.platform)))
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        build.write_bytes(original)

        target = self.root / ("tests-" + self.platform) / diagnostics.executable(self.platform, "demo")
        target.unlink()
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        target.write_bytes(b"demo")

        other = target.with_name("other")
        other.write_bytes(b"other")
        target.unlink()
        try:
            os.symlink(other, target)
        except (AttributeError, NotImplementedError, OSError):
            return
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)


class RunTests(unittest.TestCase):
    def test_run_injects_package_daemon_and_script_worker(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            (package / "COMMIT").write_text("a" * 40, encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            cases = [{
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
                "input_sha256": hashlib.sha256(b"test").hexdigest(),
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

    def test_run_rejects_stale_commit_or_mismatched_fixture_digest(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            commit = package / "COMMIT"
            commit.write_text("a" * 40, encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            row = {
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
                "input_sha256": hashlib.sha256(b"test").hexdigest(),
            }
            with patch.object(diagnostics, "verify", return_value=1), \
                    patch.object(diagnostics.subprocess, "run") as run:
                commit.write_text("b" * 40, encoding="utf8")
                with patch.object(diagnostics, "plan", return_value=[row]):
                    with self.assertRaises(ValueError):
                        diagnostics.run(root, "linux", "a" * 40)
                commit.write_text("a" * 40, encoding="utf8")
                stale = dict(row, input_sha256="0" * 64)
                with patch.object(diagnostics, "plan", return_value=[stale]):
                    with self.assertRaises(ValueError):
                        diagnostics.run(root, "linux", "a" * 40)
                run.assert_not_called()


class GuideTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-guide-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.package = self.root / "linux"
        (self.package / "skills" / "openape-session").mkdir(parents=True)
        self.skill = self.package / "skills" / "openape-session" / "SKILL.md"
        self.guide_text = (ROOT / "crates" / "cli" / "SKILL.md").read_text(encoding="utf8")
        self.skill.write_text(self.guide_text, encoding="utf8")
        (self.package / "openape").write_bytes(b"cli")
        self.commands = diagnostics.guide_commands(self.guide_text)

    def test_guide_commands_reject_missing_malformed_duplicate_and_misordered(self):
        self.assertEqual(len(diagnostics.guide_commands(self.guide_text)), 9)
        cases = {
            "missing": "\n".join(self.commands[:-1]),
            "extra": "\n".join([*self.commands, self.commands[-1]]),
            "malformed": "\n".join(["{broken", *self.commands[1:]]),
            "wrong_id": "\n".join([self.commands[0].replace('"request_id":1', '"request_id":2'),
                                   *self.commands[1:]]),
            "duplicate": "\n".join([self.commands[0], self.commands[0], *self.commands[2:]]),
            "wrong_order": "\n".join([self.commands[1], self.commands[0], *self.commands[2:]]),
        }
        for name, text in cases.items():
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    diagnostics.guide_commands(text)

    def test_discover_guide_checks_help_and_cli_output_without_connection(self):
        calls = []

        def fake_run(args, **kwargs):
            argv = [str(part) for part in args]
            calls.append((argv, kwargs))
            if argv[1:] == ["--help"]:
                return SimpleNamespace(returncode=0, stdout=(
                    "Commands:\n  session  独占调试会话。用 session --guide 查看操作示例。\n"))
            if argv[1:] == ["session", "--help"]:
                return SimpleNamespace(returncode=0, stdout="      --guide  显示随包操作指引，无需连接。\n")
            if argv[1:] == ["--via-daemon=http://127.0.0.1:9", "session", "--guide"]:
                return SimpleNamespace(returncode=0, stdout=self.guide_text)
            raise AssertionError(f"意外调用 {argv}")

        with patch.object(diagnostics.subprocess, "run", side_effect=fake_run):
            commands = diagnostics.discover_guide(self.package, "linux", "127.0.0.1:9")
        self.assertEqual(commands, self.commands)
        self.assertEqual(len(calls), 3)
        self.assertTrue(all(kwargs["env"]["COLUMNS"] == "200" for _, kwargs in calls))

    def test_discover_guide_rejects_unavailable_help_or_mismatched_guide(self):
        good = {
            "help": "Commands:\n  session  独占调试会话。用 session --guide 查看操作示例。\n",
            "session": "      --guide  显示随包操作指引，无需连接。\n",
            "guide": self.guide_text,
        }

        for mode in ("top_help", "session_help", "mismatch", "exit_code", "symlink"):
            with self.subTest(mode=mode):
                outputs = dict(good)
                returncode = 0
                if mode == "top_help":
                    outputs["help"] = "Commands:\n  session  独占调试会话。\n"
                elif mode == "session_help":
                    outputs["session"] = "      --actor <ACTOR>  审计署名。\n"
                elif mode == "mismatch":
                    outputs["guide"] = self.guide_text + "\n伪造\n"
                elif mode == "exit_code":
                    returncode = 1
                elif mode == "symlink":
                    other = self.root / "other-guide.md"
                    other.write_text(self.guide_text, encoding="utf8")
                    self.skill.unlink()
                    try:
                        os.symlink(other, self.skill)
                    except (AttributeError, NotImplementedError, OSError):
                        continue

                def fake_run(args, **kwargs):
                    argv = [str(part) for part in args]
                    if argv[1:] == ["--help"]:
                        return SimpleNamespace(returncode=0, stdout=outputs["help"])
                    if argv[1:] == ["session", "--help"]:
                        return SimpleNamespace(returncode=0, stdout=outputs["session"])
                    return SimpleNamespace(returncode=returncode, stdout=outputs["guide"])

                with patch.object(diagnostics.subprocess, "run", side_effect=fake_run):
                    with self.assertRaises(ValueError):
                        diagnostics.discover_guide(self.package, "linux", "127.0.0.1:9")
                if mode == "symlink":
                    self.skill.unlink()
                    self.skill.write_text(self.guide_text, encoding="utf8")

    def test_guide_executes_discovered_commands_and_reacquires(self):
        class FakeSocket:
            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def bind(self, address):
                pass

            def getsockname(self):
                return ("127.0.0.1", 43210)

        class FakeProcess:
            def poll(self):
                return None

            def terminate(self):
                pass

            def wait(self, timeout=None):
                return 0

        discovered = []
        sessions = []

        def fake_discover(package, platform, address):
            discovered.append((package, platform, address))
            return self.commands

        def fake_run(args, **kwargs):
            lines = [line for line in kwargs["input"].splitlines() if line]
            sessions.append(lines)
            if len(lines) == 9:
                output = [json.dumps(row, sort_keys=True) for row in receipts()]
            else:
                output = [
                    json.dumps({"request_id": 1, "status": "ok", "result": {"config_revision": 2}}),
                    json.dumps({"request_id": 9, "status": "ok", "result": "exit"}),
                ]
            return SimpleNamespace(returncode=0, stdout="\n".join(output) + "\n")

        with (
            patch.object(diagnostics, "discover_guide", side_effect=fake_discover),
            patch.object(diagnostics.socket, "socket", FakeSocket),
            patch.object(diagnostics.socket, "create_connection", lambda *args, **kwargs: FakeSocket()),
            patch.object(diagnostics.subprocess, "Popen", return_value=FakeProcess()),
            patch.object(diagnostics.subprocess, "run", side_effect=fake_run),
        ):
            payload = diagnostics.guide(self.package, "linux", "openaped")

        self.assertEqual(json.loads(payload), diagnostics.SUMMARY)
        self.assertEqual(discovered, [(self.package, "linux", "127.0.0.1:43210")])
        self.assertEqual(sessions, [self.commands, [self.commands[0], self.commands[-1]]])


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-evidence-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.platform = "linux"
        self.commit = "a" * 40
        self.package_hash = "f" * 64
        tests = self.root / "tests-linux"
        tests.mkdir()
        (tests / "build.json").write_text(
            json.dumps(dict(commit=self.commit, platform=self.platform)), encoding="utf8")
        for target in diagnostics.TARGETS:
            (tests / diagnostics.executable(self.platform, target)).write_bytes(target.encode())
        self.cases = diagnostics.plan(self.root, self.platform, self.commit, self.package_hash)
        self.directory = self.root / "diagnostics-linux"
        self.directory.mkdir()
        self.plan_text = json.dumps(self.cases)
        (self.directory / "plan.json").write_text(self.plan_text, encoding="utf8")
        rows = copy.deepcopy(self.cases)
        attachments = {}
        for row in rows:
            path = self.directory / row["attachment"]
            if row["target"] == diagnostics.GUIDE:
                path.write_bytes(json.dumps(diagnostics.SUMMARY, sort_keys=True).encode())
            else:
                lines = ["running 1 test", f"test {row['expected']} ... ok"]
                extra = {}
                if row["expected"] in diagnostics.RECOVERY:
                    observed = diagnostics.RECOVERY[row["expected"]]
                    lines.append("OPENAPE_RECOVERY " + json.dumps(observed))
                    extra["observed"] = observed
                lines.append(
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
                    "0 filtered out; finished in 0.00s"
                )
                path.write_text("\n".join(lines) + "\n", encoding="utf8")
                row.update(**extra)
            row.update(status="passed", elapsed=1, exit_code=0, sha256=self.sha256(path))
            attachments[row["attachment"]] = path.read_bytes()
        self.results_text = json.dumps(rows)
        self.attachments = attachments
        (self.directory / "results.json").write_text(self.results_text, encoding="utf8")

    @staticmethod
    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def restore(self):
        if self.directory.exists():
            shutil.rmtree(self.directory)
        self.directory.mkdir()
        (self.directory / "plan.json").write_text(self.plan_text, encoding="utf8")
        for name, data in self.attachments.items():
            (self.directory / name).write_bytes(data)
        (self.directory / "results.json").write_text(self.results_text, encoding="utf8")

    def rows(self):
        return json.loads(self.results_text)

    def write_results(self, rows):
        (self.directory / "results.json").write_text(json.dumps(rows), encoding="utf8")

    def write_plan(self, rows):
        (self.directory / "plan.json").write_text(json.dumps(rows), encoding="utf8")

    def verify(self, package_hash=None):
        return diagnostics.verify(
            self.root,
            self.platform,
            self.commit,
            self.package_hash if package_hash is None else package_hash,
        )

    def row_index(self, target, expected):
        return next(
            index for index, row in enumerate(self.cases)
            if row["target"] == target and row["expected"] == expected
        )

    def test_accepts_complete_evidence(self):
        self.assertEqual(self.verify(), len(self.cases))

    def test_rejects_missing_plan_results_rows_and_attachments(self):
        for label in ("results_file", "plan_file", "attachment", "guide_attachment"):
            with self.subTest(label=label):
                self.restore()
                if label == "results_file":
                    (self.directory / "results.json").unlink()
                elif label == "plan_file":
                    (self.directory / "plan.json").unlink()
                elif label == "attachment":
                    (self.directory / self.cases[0]["attachment"]).unlink()
                else:
                    guide = next(row for row in self.cases if row["target"] == diagnostics.GUIDE)
                    (self.directory / guide["attachment"]).unlink()
                with self.assertRaises((OSError, ValueError)):
                    self.verify()

        for label in ("result_row", "extra_row", "plan_row"):
            with self.subTest(label=label):
                self.restore()
                if label == "result_row":
                    self.write_results(self.rows()[:-1])
                elif label == "extra_row":
                    self.write_results([*self.rows(), self.rows()[-1]])
                else:
                    self.write_plan(self.cases[:-1])
                with self.assertRaises(ValueError):
                    self.verify()

    def test_rejects_cross_package_commit_platform_and_fixture_mismatches(self):
        self.restore()
        with self.assertRaises(ValueError):
            self.verify(package_hash="e" * 64)
        with self.assertRaises(ValueError):
            diagnostics.verify(self.root, self.platform, "b" * 40, self.package_hash)

        build = self.root / "tests-linux" / "build.json"
        original_build = build.read_bytes()
        build.write_text(json.dumps(dict(commit=self.commit, platform="windows")), encoding="utf8")
        with self.assertRaises(ValueError):
            self.verify()
        build.write_bytes(original_build)

        binary = self.root / "tests-linux" / diagnostics.executable(self.platform, "demo")
        original_binary = binary.read_bytes()
        other = self.root / "tests-linux" / diagnostics.executable(self.platform, "transaction")
        binary.write_bytes(other.read_bytes())
        with self.assertRaises(ValueError):
            self.verify()
        binary.write_bytes(original_binary)

        mutations = {
            "commit": "b" * 40,
            "platform": "windows",
            "target": "demo",
            "expected": "forged_test",
            "input_sha256": "0" * 64,
            "manifest_sha256": "1" * 64,
            "layer": "package",
            "simulation": "vendor",
            "attachment": "other.log",
            "case_id": "M9/demo/forged/linux",
        }
        for field, value in mutations.items():
            with self.subTest(field=field):
                self.restore()
                rows = self.rows()
                self.assertNotEqual(rows[0][field], value)
                rows[0][field] = value
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="guide_digest"):
            self.restore()
            rows = self.rows()
            guide = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            guide["input_sha256"] = "0" * 64
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="swapped_rows"):
            self.restore()
            rows = self.rows()
            rows[0], rows[1] = rows[1], rows[0]
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="swapped_attachments"):
            self.restore()
            rows = self.rows()
            first, second = rows[0], rows[1]
            first_path = self.directory / first["attachment"]
            second_path = self.directory / second["attachment"]
            first_data, second_data = first_path.read_bytes(), second_path.read_bytes()
            first_path.write_bytes(second_data)
            second_path.write_bytes(first_data)
            first["sha256"] = self.sha256(first_path)
            second["sha256"] = self.sha256(second_path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

    def test_rejects_duplicate_rows_lines_and_markers(self):
        with self.subTest(label="duplicate_row"):
            self.restore()
            rows = self.rows()
            rows[1] = rows[0]
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="duplicate_plan_row"):
            self.restore()
            self.write_plan([self.cases[0], *self.cases])
            with self.assertRaises(ValueError):
                self.verify()

        cases = {
            "duplicate_test": lambda text, expected: text.replace(
                f"test {expected} ... ok\n", f"test {expected} ... ok\ntest {expected} ... ok\n"),
            "duplicate_result": lambda text, expected: text + (
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"),
            "duplicate_running": lambda text, expected: text.replace(
                "running 1 test\n", "running 1 test\nrunning 1 test\n"),
            "extra_test": lambda text, expected: text.replace(
                "running 1 test\n", "running 1 test\ntest other ... ok\n"),
        }
        for label, mutate in cases.items():
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = rows[0]
                path = self.directory / row["attachment"]
                path.write_text(mutate(path.read_text(encoding="utf8"), row["expected"]), encoding="utf8")
                row["sha256"] = self.sha256(path)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="duplicate_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] in diagnostics.RECOVERY)
            path = self.directory / row["attachment"]
            marker = next(
                line for line in path.read_text(encoding="utf8").splitlines()
                if line.startswith("OPENAPE_RECOVERY ")
            )
            path.write_text(
                path.read_text(encoding="utf8").replace(marker, marker + "\n" + marker),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

    def test_rejects_skipped_ignored_and_nonfinite_results(self):
        with self.subTest(label="ignored_log"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                "running 1 test\n"
                f"test {row['expected']} ... ignored\n"
                "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n",
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="result_line_ignored"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    "1 passed; 0 failed; 0 ignored", "1 passed; 0 failed; 1 ignored"),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        for field, value in (
            ("status", "skipped"), ("exit_code", 1), ("elapsed", -1),
            ("elapsed", True), ("elapsed", float("nan")), ("elapsed", "1"),
        ):
            with self.subTest(field=field, value=value):
                self.restore()
                rows = self.rows()
                rows[0][field] = value
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

    def test_rejects_forged_logs_recovery_guides_and_attachments(self):
        with self.subTest(label="wrong_test_name"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    f"test {row['expected']} ... ok", "test forged_test ... ok"),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        for label, replacement in (
            ("missing_running_header", ("running 1 test\n", "")),
            ("result_count", ("1 passed; 0 failed", "2 passed; 0 failed")),
            ("trailing_result_text", ("0 filtered out", "0 filtered out; forged")),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = rows[0]
                path = self.directory / row["attachment"]
                path.write_text(
                    path.read_text(encoding="utf8").replace(*replacement),
                    encoding="utf8",
                )
                row["sha256"] = self.sha256(path)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="forged_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] in diagnostics.RECOVERY)
            path = self.directory / row["attachment"]
            observed = dict(row["observed"])
            observed["restored"] = not observed["restored"]
            lines = [
                line if not line.startswith("OPENAPE_RECOVERY ")
                else "OPENAPE_RECOVERY " + json.dumps(observed)
                for line in path.read_text(encoding="utf8").splitlines()
            ]
            path.write_text("\n".join(lines) + "\n", encoding="utf8")
            row["observed"] = observed
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="unexpected_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] not in diagnostics.RECOVERY
                       and row["target"] != diagnostics.GUIDE)
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    "test result: ", 'OPENAPE_RECOVERY {"restored":true}\ntest result: '),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="extra_field"):
            self.restore()
            rows = self.rows()
            rows[0]["forged"] = True
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="forged_sha"):
            self.restore()
            rows = self.rows()
            rows[0]["sha256"] = "0" * 64
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="forged_guide"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            path = self.directory / row["attachment"]
            summary = dict(diagnostics.SUMMARY, reacquired=False)
            path.write_bytes(json.dumps(summary, sort_keys=True).encode())
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="non_utf8"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_bytes(b"\xff\xfe")
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="symlink_attachment"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            target = self.directory / rows[1]["attachment"]
            path.unlink()
            try:
                os.symlink(target, path)
            except (AttributeError, NotImplementedError, OSError):
                pass
            else:
                row["sha256"] = self.sha256(target)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="symlink_results"):
            self.restore()
            results = self.directory / "results.json"
            target = self.directory / "results-copy.json"
            target.write_text(self.results_text, encoding="utf8")
            results.unlink()
            try:
                os.symlink(target, results)
            except (AttributeError, NotImplementedError, OSError):
                pass
            else:
                with self.assertRaises(ValueError):
                    self.verify()


if __name__ == "__main__":
    unittest.main()
