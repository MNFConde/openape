"""Offline contract tests for mutation_worker; never invokes Cargo or the network."""
from __future__ import annotations

import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

MODULE_PATH = Path(__file__).with_name("mutation_worker.py")
TEMP_ROOT = Path(__file__).resolve().parents[1] / "tmp/p10cloud/runner"
TEMP_ROOT.mkdir(parents=True, exist_ok=True)
SPEC = importlib.util.spec_from_file_location("openape_mutation_worker", MODULE_PATH)
worker = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(worker)
receive = worker.RECEIVE


def block(target: str, passed: list[str], failed: list[str] | None = None) -> str:
    failed = failed or []
    lines = [f"     Running unittests {target} (target/deps/example)"]
    if passed:
        lines += ["successes:", *["    " + name for name in passed]]
    if failed:
        lines += ["failures:", *["    " + name for name in failed]]
    status = "FAILED" if failed else "ok"
    lines.append(f"test result: {status}. {len(passed)} passed; {len(failed)} failed; 0 ignored; finished in 0.01s")
    return "\n".join(lines) + "\n"


class MutationWorkerContract(unittest.TestCase):
    def test_tool_validator_import_works_via_script_package_and_importlib(self):
        self.assertTrue(callable(worker.RECEIVE.verify_control))
        self.assertTrue(callable(worker.RECEIVE.verify_point))
        spec = importlib.util.spec_from_file_location("isolated_mutation_worker", MODULE_PATH)
        self.assertIsNotNone(spec)
        isolated = importlib.util.module_from_spec(spec)
        assert spec and spec.loader
        spec.loader.exec_module(isolated)
        self.assertTrue(callable(isolated.RECEIVE.verify_point))

    def test_harness_qualifies_names_and_checks_complete_lists(self):
        result = worker.harness(block("src/lib.rs", ["module::works"]) +
                                block("tests/io.rs", ["roundtrip"]))
        self.assertEqual(result["counts"], [2, 0, 0])
        self.assertEqual(result["passed"], ["src/lib.rs::module::works", "tests/io.rs::roundtrip"])
        with self.assertRaises(ValueError):
            worker.harness(block("tests/io.rs", ["roundtrip"]).replace("1 passed", "2 passed"))

    def test_baseline_accepts_arbitrary_complete_list_and_checks_metadata(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            path = Path(tmp) / "baseline.json"
            names = ["tests/a.rs::a", "tests/b.rs::b"]
            path.write_text(json.dumps(names))
            self.assertEqual(worker.load_baseline(path, "sample"), names)
            metadata = {"schema": worker.BASELINE_SCHEMA, "package": "sample", "names": names,
                        "count": 2, "names_sha256": worker.sha(worker.canonical_json(names))}
            path.write_text(json.dumps(metadata))
            self.assertEqual(worker.load_baseline(path, "sample"), names)
            metadata["count"] = 385
            path.write_text(json.dumps(metadata))
            with self.assertRaises(ValueError):
                worker.load_baseline(path, "sample")

    def test_key_must_be_inside_explicit_package_and_match_source_bytes(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp)
            file = root / "crates/sample/src/lib.rs"
            file.parent.mkdir(parents=True)
            source = b"fn check() { true }\n"
            file.write_bytes(source)
            start = source.index(b"true")
            raw = json.dumps(["crates/sample/src/lib.rs", "m", "check", start,
                              start + 4, "true", "false"])
            key = worker.parse_key(raw, root, "crates/sample")
            self.assertEqual(key["mutated_sha256"], worker.sha(source.replace(b"true", b"false")))
            outside = json.dumps(["crates/other/src/lib.rs", "m", "check", start,
                                  start + 4, "true", "false"])
            with self.assertRaises(ValueError):
                worker.parse_key(outside, root, "crates/sample")

    def test_examples_are_selected_by_baseline_names_even_when_default_test_is_false(self):
        self.assertTrue(worker.validate_example_baseline(
            ["examples/formats.rs::tests::roundtrip"], ["examples/formats.rs"]))
        self.assertFalse(worker.validate_example_baseline(["src/lib.rs::works"], []))
        with self.assertRaisesRegex(ValueError, "absent from Cargo metadata"):
            worker.validate_example_baseline(["examples/missing.rs::case"], ["examples/formats.rs"])
        with self.assertRaisesRegex(ValueError, "no example targets"):
            worker.validate_example_baseline(["examples/formats.rs::case"], [])
        with patch.object(worker, "run_command", return_value={"status": "SURVIVED", "code": 0,
                        "tests": worker.harness(block("src/lib.rs", ["works"])), "errors": [],
                        "compiler_codes": [], "parse_error": None, "invalid_at_mutation": False,
                        "seconds": 0.01}) as run:
            self.assertTrue(worker.package_uses_examples(["src/lib.rs::works",
                                                          "examples/formats.rs::tests::roundtrip"]))
            worker.run_suite(Path("/w"), "sample", Path("/w/crates/sample"), Path("/target"),
                             {}, True, 1.0)
            self.assertEqual(run.call_count, 2)
            self.assertIn("--examples", run.call_args_list[1].args[0])
        self.assertFalse(worker.package_uses_examples(["src/lib.rs::works"]))

    def test_only_helper_dependencies_are_selected_and_cold_timeout_is_partial(self):
        meta = {"packages": [
            {"name": "sample", "dependencies": [{"name": "openape-script"}]},
            {"name": "openape-script", "dependencies": []},
            {"name": "openape-cli", "dependencies": []},
        ]}
        self.assertEqual(worker.helper_dependencies(meta, "sample"), {"sample", "openape-script"})
        class TimedBuild:
            def communicate(self, timeout):
                raise worker.subprocess.TimeoutExpired("cargo", timeout)

        with patch.object(worker.subprocess, "Popen", return_value=TimedBuild()), \
             patch.object(worker, "terminate_process_group", return_value=b""):
            self.assertFalse(worker.build_helpers(Path("/w"), Path("/target"), {},
                                                  {"sample", "openape-script", "openape-cli"}, 2))
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            output = Path(tmp)
            summary = worker.write_summary(output, {"schema": worker.SCHEMA, "package": "sample"},
                [], "source", "baseline", True, [], Path(tmp))
            self.assertTrue(summary["budget_exhausted"])
            self.assertEqual(json.loads((output / "summary.json").read_text())["completed"], 0)

    def test_execute_captures_missing_baseline_as_independent_passed_array(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp) / "workspace"
            root.mkdir()
            (root / "Cargo.toml").write_text("workspace")
            package_dir = root / "crates/sample"
            package_dir.mkdir(parents=True)
            (package_dir / "Cargo.toml").write_text("package")
            baseline_path = Path(tmp) / "captured-baseline.json"
            keys = Path(tmp) / "keys.json"
            keys.write_text("[]")
            output = Path(tmp) / "out"
            names = ["examples/formats.rs::tests::roundtrip"]
            run = {"status": "SURVIVED", "tests": {"counts": [1, 0, 0], "passed": names,
                "failed": [], "ignored": [], "targets": [{"target": "examples/formats.rs",
                "counts": [1, 0, 0], "passed": names, "failed": []}]}, "commands": []}
            with patch.object(worker, "package_metadata", return_value={"package_root": "crates/sample",
                    "example_targets": ["examples/formats.rs"]}), \
                 patch.object(worker, "source_files", return_value=[Path("Cargo.toml"),
                     Path("crates/sample/Cargo.toml")]), \
                 patch.object(worker.subprocess, "check_output", return_value=json.dumps({"packages": [
                     {"name": "sample", "dependencies": []}]}).encode()), \
                 patch.object(worker, "build_helpers", return_value=True), \
                 patch.object(worker, "suite_with_deadline", return_value=run) as suite:
                code = worker.execute(root, keys, baseline_path, output, "sample", 10, True)
            self.assertEqual(code, 0)
            self.assertEqual(json.loads(baseline_path.read_text()), names)
            control = json.loads((output / "control.json").read_text())
            self.assertTrue(control["examples"])
            self.assertEqual(control["passed"], names)
            self.assertEqual(suite.call_args.args[5], True)

    def test_capture_baseline_skips_examples_when_cargo_metadata_has_none(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp) / "workspace"
            root.mkdir()
            (root / "Cargo.toml").write_text("workspace")
            package_dir = root / "crates/workbench"
            package_dir.mkdir(parents=True)
            (package_dir / "Cargo.toml").write_text("package")
            baseline_path = Path(tmp) / "captured-baseline.json"
            keys = Path(tmp) / "keys.json"
            keys.write_text("[]")
            output = Path(tmp) / "out"
            names = ["src/lib.rs::works"]
            control_run = {"status": "SURVIVED", "tests": {"counts": [1, 0, 0], "passed": names,
                "failed": [], "ignored": [], "targets": [{"target": "src/lib.rs",
                "counts": [1, 0, 0], "passed": names, "failed": []}]}, "commands": []}
            with patch.object(worker, "package_metadata", return_value={"package_root": "crates/workbench",
                    "example_targets": []}), \
                 patch.object(worker, "source_files", return_value=[Path("Cargo.toml"),
                     Path("crates/workbench/Cargo.toml")]), \
                 patch.object(worker.subprocess, "check_output", return_value=json.dumps({"packages": [
                     {"name": "openape-workbench", "dependencies": []}]}).encode()), \
                 patch.object(worker, "build_helpers", return_value=True), \
                 patch.object(worker, "suite_with_deadline", return_value=control_run) as suite:
                code = worker.execute(root, keys, baseline_path, output, "openape-workbench", 10, True)
            self.assertEqual(code, 0)
            self.assertEqual(json.loads(baseline_path.read_text()), names)
            control = json.loads((output / "control.json").read_text())
            self.assertFalse(control["examples"])
            self.assertFalse(suite.call_args.args[5])

    def test_package_metadata_lists_example_targets_only_from_selected_package(self):
        workspace = Path("/workspace")
        meta = {"workspace_root": str(workspace), "packages": [
            {"name": "sample", "manifest_path": str(workspace / "crates/sample/Cargo.toml"),
             "targets": [{"kind": ["lib"], "src_path": str(workspace / "crates/sample/src/lib.rs")},
                         {"kind": ["example"], "src_path": str(workspace / "crates/sample/examples/demo.rs")}]},
            {"name": "other", "manifest_path": str(workspace / "crates/other/Cargo.toml"),
             "targets": [{"kind": ["example"], "src_path": str(workspace / "crates/other/examples/other.rs")}]},
        ]}
        with patch.object(worker.subprocess, "check_output", return_value=json.dumps(meta).encode()):
            info = worker.package_metadata(workspace, "sample")
        self.assertEqual(info["example_targets"], ["examples/demo.rs"])

    def test_explicit_example_baseline_still_requires_exact_test_name_match(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp) / "workspace"
            root.mkdir()
            (root / "Cargo.toml").write_text("workspace")
            package_dir = root / "crates/sample"
            package_dir.mkdir(parents=True)
            (package_dir / "Cargo.toml").write_text("package")
            baseline_path = Path(tmp) / "baseline.json"
            expected = ["examples/formats.rs::tests::expected"]
            baseline_path.write_text(json.dumps(expected))
            keys = Path(tmp) / "keys.json"
            keys.write_text("[]")
            output = Path(tmp) / "out"
            actual = ["examples/formats.rs::tests::actual"]
            control_run = {"status": "SURVIVED", "tests": {"counts": [1, 0, 0], "passed": actual,
                "failed": [], "ignored": [], "targets": [{"target": "examples/formats.rs",
                "counts": [1, 0, 0], "passed": actual, "failed": []}]}, "commands": []}
            with patch.object(worker, "package_metadata", return_value={"package_root": "crates/sample",
                    "example_targets": ["examples/formats.rs"]}), \
                 patch.object(worker, "source_files", return_value=[Path("Cargo.toml"),
                     Path("crates/sample/Cargo.toml")]), \
                 patch.object(worker.subprocess, "check_output", return_value=json.dumps({"packages": [
                     {"name": "sample", "dependencies": []}]}).encode()), \
                 patch.object(worker, "build_helpers", return_value=True), \
                 patch.object(worker, "suite_with_deadline", return_value=control_run) as suite:
                with self.assertRaisesRegex(RuntimeError, "control differs"):
                    worker.execute(root, keys, baseline_path, output, "sample", 10)
            self.assertTrue(suite.call_args.args[5])
            rejected = json.loads((output / "rejected-control.json").read_text())
            self.assertEqual(rejected["missing"], expected)
            self.assertEqual(rejected["unexpected"], actual)

    def test_cold_helper_timeout_returns_75_and_writes_partial_summary(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp) / "workspace"
            root.mkdir()
            (root / "Cargo.toml").write_text("workspace")
            package_dir = root / "crates/sample"
            package_dir.mkdir(parents=True)
            (package_dir / "Cargo.toml").write_text("package")
            baseline_path = Path(tmp) / "baseline.json"
            baseline_path.write_text(json.dumps(["src/lib.rs::case"]))
            keys = Path(tmp) / "keys.json"
            keys.write_text("[]")
            output = Path(tmp) / "out"
            metadata = {"packages": [{"name": "sample", "dependencies": [
                {"name": "openape-script"}]}, {"name": "openape-script", "dependencies": []}]}
            with patch.object(worker, "package_metadata", return_value={"package_root": "crates/sample",
                    "example_targets": []}), \
                 patch.object(worker, "source_files", return_value=[Path("Cargo.toml"),
                     Path("crates/sample/Cargo.toml")]), \
                 patch.object(worker.subprocess, "check_output", return_value=json.dumps(metadata).encode()), \
                 patch.object(worker, "build_helpers", return_value=False):
                code = worker.execute(root, keys, baseline_path, output, "sample", 10)
            self.assertEqual(code, worker.EXIT_BUDGET)
            summary = json.loads((output / "summary.json").read_text())
            self.assertTrue(summary["budget_exhausted"])
            self.assertEqual(summary["completed"], 0)

    def test_atomic_receipt_and_strict_resume_metadata(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            path = Path(tmp) / "point.json"
            row = {"schema": worker.SCHEMA, "id": "id", "package": "sample",
                   "source_digest": "src", "baseline_digest": "base", "status": "SURVIVED",
                   "source_sha256": "file", "mutant_sha256": "mutant", "attempts": []}
            source_root = Path(tmp)
            (source_root / "sample.rs").write_bytes(b"x")
            worker.atomic_json(path, row)
            with self.assertRaises(ValueError):
                worker.validate_point(path, {"id": "id", "input_sha256": "file",
                    "mutated_sha256": "mutant", "file": "sample.rs"}, "sample", "src", [], source_root)
            self.assertFalse(list(path.parent.glob("*.partial")))

    def test_control_and_point_use_receive_agent_validation_contract(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp)
            file = root / "crates/sample/src/lib.rs"
            file.parent.mkdir(parents=True)
            original = b"fn check() { true }\n"
            file.write_bytes(original)
            start = original.index(b"true")
            raw = json.dumps(["crates/sample/src/lib.rs", "m", "check", start,
                              start + 4, "true", "false"])
            key = worker.parse_key(raw, root, "crates/sample")
            baseline = ["src/lib.rs::case"]
            baseline_hash = receive.baseline_digest(baseline)
            source_digest = "d" * 64
            command_tests = {"counts": [0, 1, 0], "passed": [], "failed": baseline,
                             "ignored": [], "targets": [{"target": "src/lib.rs",
                             "counts": [0, 1, 0], "passed": [], "failed": baseline}]}
            command = {"status": "KILLED", "code": 101, "tests": command_tests,
                       "seconds": 0.01}
            attempt = {"status": "KILLED", "tests": command_tests, "commands": [command]}
            point = {"schema": worker.SCHEMA, "package": "sample", "source_digest": source_digest,
                     "baseline_digest": baseline_hash, "id": raw, "status": "KILLED",
                     "source_sha256": worker.sha(original),
                     "mutant_sha256": key["mutated_sha256"], "attempts": [attempt, attempt]}
            control = {"schema": worker.SCHEMA, "package": "sample", "source_digest": source_digest,
                       "baseline_digest": baseline_hash, "baseline_count": 1, "examples": False,
                       "passed": baseline, "counts": [1, 0, 0],
                       "targets": [{"target": "src/lib.rs", "counts": [1, 0, 0],
                                    "passed": baseline, "failed": []}]}
            self.assertEqual(receive.verify_control(control, baseline, 0,
                source_digest=source_digest, package="sample"), "worker-v1")
            self.assertEqual(receive.verify_point(point, raw, original, baseline,
                schema="worker-v1", package="sample", source_digest=source_digest), "KILLED")
            path = root / "point.json"
            worker.atomic_json(path, point)
            self.assertEqual(worker.validate_point(path, key, "sample", source_digest, baseline, root), point)

    def test_timeout_and_invalid_compile_statuses_are_not_misclassified(self):
        class Timed:
            returncode = -15
            def communicate(self, timeout):
                return b"", None
        with patch.object(worker.subprocess, "Popen", return_value=Timed()):
            row = worker.run_command(["cargo"], Path("/workspace"), {}, 0.01, Path("/workspace"))
        # The mock completes immediately; it must remain a parse error, never a false pass.
        self.assertEqual(row["status"], "ERROR")
        mutation = {"file": "crates/sample/src/lib.rs", "package_file": "src/lib.rs",
                    "source_line": 7}
        diagnostic = "error: incompatible type\n  --> src/lib.rs:7:2\n"
        self.assertTrue(worker.invalid_at_mutation(diagnostic, mutation))

    def test_budget_deadline_returns_timeout_without_starting_cargo(self):
        result = worker.suite_with_deadline(Path("/w"), "sample", Path("/w/sample"),
                                            Path("/target"), {}, False, 0.0)
        self.assertEqual(result, {"status": "TIMEOUT", "tests": None, "commands": []})

    @unittest.skipIf(os.name == "nt", "POSIX killpg assertions")
    def test_budget_kills_entire_posix_process_group(self):
        class TerminatingProcess:
            pid = 54321
            calls = 0
            def communicate(self, timeout=None):
                self.calls += 1
                if self.calls == 1:
                    raise worker.subprocess.TimeoutExpired("cargo", timeout)
                return b"terminated", None

        process = TerminatingProcess()
        with patch.object(worker.os, "killpg") as killpg:
            raw = worker.terminate_process_group(process)
        self.assertEqual(raw, b"terminated")
        self.assertEqual([call.args for call in killpg.call_args_list], [
            (process.pid, worker.signal.SIGTERM), (process.pid, worker.signal.SIGKILL)])

    def test_budget_deadline_is_rechecked_between_examples_command(self):
        success = {"status": "SURVIVED", "code": 0,
                   "tests": worker.harness(block("src/lib.rs", ["works"])),
                   "errors": [], "compiler_codes": [], "parse_error": None,
                   "invalid_at_mutation": False, "seconds": 0.01}
        with patch.object(worker, "run_command", return_value=success) as run, \
             patch.object(worker.time, "monotonic", side_effect=[0.0, 2.0]):
            result = worker.run_suite(Path("/w"), "sample", Path("/w/sample"),
                Path("/target"), {}, True, 10.0, deadline=1.0)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(result["status"], "TIMEOUT")
        self.assertEqual(result["commands"][1]["code"], 124)

    def test_point_restores_source_and_requires_repeatable_kill(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp)
            file = root / "crates/sample/src/lib.rs"
            file.parent.mkdir(parents=True)
            original = b"fn check() { true }\n"
            file.write_bytes(original)
            start = original.index(b"true")
            raw = json.dumps(["crates/sample/src/lib.rs", "m", "check", start,
                              start + 4, "true", "false"])
            key = worker.parse_key(raw, root, "crates/sample")
            failed = {"status": "KILLED", "tests": {"counts": [0, 1, 0],
                "passed": [], "failed": ["src/lib.rs::case"], "ignored": [], "targets": []},
                "commands": []}
            with patch.object(worker, "suite_with_deadline", side_effect=[failed, failed]) as run:
                row = worker.classify_point(root, "sample", root / "crates/sample", root / "target",
                    {}, False, key, {"passed": ["src/lib.rs::case"], "counts": [1, 0, 0]},
                    worker.time.monotonic() + 10)
            self.assertEqual(row["status"], "KILLED")
            self.assertEqual(run.call_count, 2)
            self.assertEqual(file.read_bytes(), original)

    def test_survivor_requires_exact_arbitrary_baseline_not_385(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp)
            file = root / "crates/sample/src/lib.rs"
            file.parent.mkdir(parents=True)
            original = b"fn check() { true }\n"
            file.write_bytes(original)
            start = original.index(b"true")
            key = worker.parse_key(json.dumps(["crates/sample/src/lib.rs", "m", "check", start,
                start + 4, "true", "true "]), root, "crates/sample")
            tests = {"counts": [2, 0, 0], "passed": ["tests/a.rs::a", "tests/a.rs::b"],
                     "failed": [], "ignored": [], "targets": []}
            suite = {"status": "SURVIVED", "tests": tests, "commands": []}
            with patch.object(worker, "suite_with_deadline", return_value=suite) as run:
                row = worker.classify_point(root, "sample", root / "crates/sample", root / "target",
                    {}, False, key, {"passed": tests["passed"], "counts": tests["counts"]},
                    worker.time.monotonic() + 10)
            self.assertEqual(row["status"], "SURVIVED")
            self.assertEqual(run.call_count, 1)
            self.assertEqual(file.read_bytes(), original)

    def test_copy_uses_only_git_tracked_files_and_skips_artifact_trees(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as tmp:
            root = Path(tmp) / "source"
            root.mkdir()
            (root / "Cargo.toml").write_text("tracked")
            with patch.object(worker.subprocess, "check_output", return_value=b"Cargo.toml\0tmp/x\0target/x\0"):
                files = worker.source_files(root)
            self.assertEqual([path.as_posix() for path in files], ["Cargo.toml"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
