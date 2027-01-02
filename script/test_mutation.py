"""Offline tests for mutation orchestration and the workspace coverage plan."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
import sys
from pathlib import Path
from unittest.mock import call, patch

SCRIPT = Path(__file__).with_name("mutation.py")
sys.path.insert(0, str(SCRIPT.parent))
SPEC = importlib.util.spec_from_file_location("openape_mutation", SCRIPT)
mutation = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(mutation)

TEMP_ROOT = Path(__file__).resolve().parents[1] / "tmp/p10cloud/receive"
REVISION = "1" * 40
BASELINE = ["src/lib.rs::tests::works"]
PACKAGE = "sample"


def mid(path: str, marker: str = "x") -> str:
    return json.dumps([path, "sample::module", "sample::case", 4, 5, "7", marker],
                      separators=(",", ":"))


def write_plan(path: Path, rows: list[dict]) -> None:
    path.write_text("".join(json.dumps(row, separators=(",", ":")) + "\n" for row in rows),
                    encoding="utf-8")


def namespace(directory: Path, *, execute: bool = False, publish: bool = False,
              resume: list[Path] | None = None):
    return type("Args", (), {"head": REVISION, "full": True, "base": None,
        "ids": directory / "ids.jsonl", "plan": None, "package": "sample",
        "baseline": directory / "baseline.json", "resume": resume or [],
        "durations": None, "shards": 1, "minutes": 30.0, "startup_seconds": 0.0,
        "estimate_seconds": 100.0, "dir": directory / "run", "execute": execute,
        "publish": publish, "gh": "gh"})()


class MutationEntryTests(unittest.TestCase):
    def setUp(self) -> None:
        TEMP_ROOT.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix="mutation-entry-test-", dir=TEMP_ROOT)
        self.root = Path(self.temp.name)
        self.plan = self.root / "plan.log"
        self.first = mid("crates/sample/src/lib.rs", "8")
        self.second = mid("crates/sample/src/other.rs", "9")
        self.other = mid("crates/other/src/lib.rs", "6")
        self.manifests = {
            "crates/sample/Cargo.toml": b'[package]\nname="sample"\n',
            "crates/other/Cargo.toml": b'[package]\nname="other"\n',
        }

    def tearDown(self) -> None:
        self.temp.cleanup()

    def git_bytes(self, _root: Path, _revision: str, path: str) -> bytes:
        return self.manifests[path]

    def test_covered_ids_filters_package_and_uncovered_rows_preserving_raw_id(self) -> None:
        vendor = mid("vendor/copied/src/lib.rs", "v")
        write_plan(self.plan, [
            {"id": self.first, "file": "crates/sample/src/lib.rs", "covered": True},
            {"id": self.second, "file": "crates/sample/src/other.rs", "covered": False},
            {"id": self.other, "file": "crates/other/src/lib.rs", "covered": True},
            {"id": vendor, "file": "vendor/copied/src/lib.rs", "covered": True},
        ])
        with patch.object(mutation.receive, "git_bytes", side_effect=self.git_bytes):
            self.assertEqual(mutation.covered_ids(self.plan, REVISION, "sample"), [self.first])

    def test_covered_ids_rejects_duplicate_package_point(self) -> None:
        write_plan(self.plan, [
            {"id": self.first, "file": "crates/sample/src/lib.rs", "covered": True},
            {"id": self.first, "file": "crates/sample/src/lib.rs", "covered": False},
        ])
        with patch.object(mutation.receive, "git_bytes", side_effect=self.git_bytes):
            with self.assertRaisesRegex(ValueError, "duplicate coverage record"):
                mutation.covered_ids(self.plan, REVISION, "sample")

    def test_covered_ids_rejects_malformed_and_inconsistent_paths(self) -> None:
        cases = [
            ([{"id": self.first, "file": "crates/sample/src/other.rs", "covered": True}], "inconsistent path"),
            ([{"id": mid("vendor/copied/src/lib.rs"), "file": "vendor/other/src/lib.rs", "covered": True}],
             "inconsistent vendor path"),
            ([{"id": self.first, "file": "crates/sample/src/lib.rs", "covered": 1}], "malformed coverage"),
        ]
        for rows, error in cases:
            with self.subTest(error=error):
                write_plan(self.plan, rows)
                with patch.object(mutation.receive, "git_bytes", side_effect=self.git_bytes):
                    with self.assertRaisesRegex(ValueError, error):
                        mutation.covered_ids(self.plan, REVISION, "sample")

    def test_covered_ids_rejects_bad_id_and_absent_package(self) -> None:
        write_plan(self.plan, [{"id": "not-json", "file": "crates/sample/src/lib.rs", "covered": True}])
        with self.assertRaises(ValueError):
            mutation.covered_ids(self.plan, REVISION, "sample")
        write_plan(self.plan, [{"id": self.other, "file": "crates/other/src/lib.rs", "covered": True}])
        with patch.object(mutation.receive, "git_bytes", side_effect=self.git_bytes):
            with self.assertRaisesRegex(ValueError, "package absent"):
                mutation.covered_ids(self.plan, REVISION, "sample")

    def test_plan_cli_routes_only_covered_ids_without_execution(self) -> None:
        write_plan(self.plan, [
            {"id": self.first, "file": "crates/sample/src/lib.rs", "covered": True},
            {"id": self.second, "file": "crates/sample/src/other.rs", "covered": False},
        ])
        args = ["--plan", str(self.plan), "--baseline", str(self.root / "baseline.json"),
                "--dir", str(self.root / "run"), "--package", "sample", "--full", "--head", REVISION]
        plan = {"executor": "local", "estimated_seconds": 1.0,
                "shards": [{"ids": [self.first]}]}
        with patch.object(mutation.route, "working_tree_dirty", return_value=False), \
             patch.object(mutation.route, "resolve_commit", return_value=REVISION), \
             patch.object(mutation.receive, "git_bytes", side_effect=self.git_bytes), \
             patch.object(mutation.worker, "load_baseline", return_value=BASELINE), \
             patch.object(mutation, "prior_results", return_value=set()), \
             patch.object(mutation.route, "load_durations", return_value={}), \
             patch.object(mutation.route, "build_plan", return_value=plan) as build, \
             patch.object(mutation, "check_ids") as check:
            with patch.object(mutation.sys, "argv", ["mutation.py", *args]):
                self.assertEqual(mutation.main(), 0)
        self.assertEqual(build.call_args.args[0], [self.first])
        check.assert_called_once_with([self.first], REVISION, "sample")
        self.assertTrue((self.root / "run/plan.json").is_file())

    def test_resume_checks_identity_revalidates_and_rejects_overlaps(self):
        with self.assertRaisesRegex(ValueError, "no execution metadata"):
            mutation.prior_results([self.root], REVISION, PACKAGE, BASELINE)
        meta = dict(source=REVISION, package=PACKAGE, baseline=BASELINE, ids=[self.first])
        (self.root / "local.json").write_text(json.dumps(meta), encoding="utf-8")
        for revision, package, baseline in (("2" * 40, PACKAGE, BASELINE),
                                             (REVISION, "other", BASELINE),
                                             (REVISION, PACKAGE, ["different"])):
            with self.assertRaisesRegex(ValueError, "cannot reuse"):
                mutation.prior_results([self.root], revision, package, baseline)
        # A saved completion list alone is not evidence.
        (self.root / "completed.json").write_text(json.dumps([self.first]), encoding="utf-8")
        self.assertEqual(mutation.prior_results([self.root], REVISION, PACKAGE, BASELINE), set())
        with patch.object(mutation, "local_completed", return_value={self.first}):
            with self.assertRaisesRegex(ValueError, "duplicate completed"):
                mutation.prior_results([self.root, self.root], REVISION, PACKAGE, BASELINE)

    def test_resume_completed_ids_are_excluded_from_new_plan(self) -> None:
        args = namespace(self.root, resume=[self.root / "prior"])
        plan = {"executor": "local", "estimated_seconds": 1.0, "shards": [{"ids": [self.second]}]}
        with patch.object(mutation.route, "working_tree_dirty", return_value=False), \
             patch.object(mutation.route, "resolve_commit", return_value=REVISION), \
             patch.object(mutation.route, "read_ids", return_value=[self.first, self.second]), \
             patch.object(mutation.worker, "load_baseline", return_value=BASELINE), \
             patch.object(mutation, "prior_results", return_value={self.first}), \
             patch.object(mutation.route, "load_durations", return_value={}), \
             patch.object(mutation.route, "build_plan", return_value=plan) as build, \
             patch.object(mutation, "check_ids"):
            self.assertEqual(mutation.run(args), 0)
        self.assertEqual(build.call_args.kwargs["completed"], {self.first})

    def test_budget_handoff_without_publish_never_calls_publish_or_make_job(self) -> None:
        args = namespace(self.root, execute=True, publish=False)
        plan = {"executor": "local", "estimated_seconds": 1.0, "shards": [{"ids": [self.first, self.second]}]}
        stdout = io.StringIO()
        with patch.object(mutation.route, "working_tree_dirty", return_value=False), \
             patch.object(mutation.route, "resolve_commit", return_value=REVISION), \
             patch.object(mutation.route, "read_ids", return_value=[self.first, self.second]), \
             patch.object(mutation.worker, "load_baseline", return_value=BASELINE), \
             patch.object(mutation, "prior_results", return_value=set()), \
             patch.object(mutation.route, "load_durations", return_value={}), \
             patch.object(mutation.route, "build_plan", return_value=plan), \
             patch.object(mutation, "check_ids"), \
             patch.object(mutation, "execute_local", return_value=(mutation.worker.EXIT_BUDGET, {self.first})), \
             patch.object(mutation.route, "balanced_shards", return_value=[[self.second]]), \
             patch.object(mutation, "make_job") as make_job, \
             patch.object(mutation, "publish") as publish, contextlib.redirect_stdout(stdout):
            self.assertEqual(mutation.run(args), mutation.worker.EXIT_BUDGET)
        self.assertIn("Actions required", stdout.getvalue())
        handoff = json.loads((args.dir / "handoff.json").read_text(encoding="utf-8"))
        self.assertEqual(handoff, {"remaining": [self.second], "completed": [self.first]})
        make_job.assert_not_called()
        publish.assert_not_called()

    def test_actions_budget_without_publish_is_not_authorized_to_push(self) -> None:
        args = namespace(self.root, execute=True, publish=False)
        plan = {"executor": "actions", "estimated_seconds": 1801.0,
                "shards": [{"ids": [self.first, self.second]}]}
        with patch.object(mutation.route, "working_tree_dirty", return_value=False), \
             patch.object(mutation.route, "resolve_commit", return_value=REVISION), \
             patch.object(mutation.route, "read_ids", return_value=[self.first, self.second]), \
             patch.object(mutation.worker, "load_baseline", return_value=BASELINE), \
             patch.object(mutation, "prior_results", return_value=set()), \
             patch.object(mutation.route, "load_durations", return_value={}), \
             patch.object(mutation.route, "build_plan", return_value=plan), \
             patch.object(mutation, "check_ids"), patch.object(mutation, "make_job") as make_job, \
             patch.object(mutation, "publish") as publish:
            self.assertEqual(mutation.run(args), mutation.worker.EXIT_BUDGET)
        make_job.assert_not_called()
        publish.assert_not_called()
        self.assertFalse((args.dir / "info.json").exists())

    def test_publish_requires_execute_at_cli_boundary(self) -> None:
        stderr = io.StringIO()
        args = ["--ids", str(self.root / "ids.json"), "--baseline", str(self.root / "baseline.json"),
                "--dir", str(self.root / "run"), "--package", "sample", "--full", "--publish"]
        with contextlib.redirect_stderr(stderr), patch.object(mutation, "publish") as publish:
            with self.assertRaises(SystemExit) as raised:
                with patch.object(mutation.sys, "argv", ["mutation.py", *args]):
                    mutation.main()
        self.assertEqual(raised.exception.code, 2)
        self.assertIn("--publish requires --execute", stderr.getvalue())
        publish.assert_not_called()

    def test_snapshot_build_is_isolated_and_never_pushes(self) -> None:
        root = self.root / "snapshot-root"
        (root / ".github/workflows").mkdir(parents=True)
        (root / "script").mkdir()
        (root / ".github/workflows/mutation.yml").write_text("workflow fixture", encoding="utf-8")
        (root / "script/mutation_worker.py").write_text("worker fixture", encoding="utf-8")
        (root / "script/mutation_receive.py").write_text("receive fixture", encoding="utf-8")
        output = self.root / "snapshot"
        output.mkdir()
        outputs = iter(["d" * 40] * 10 + ["e" * 40, "f" * 40])

        def fake_git(*args, **kwargs):
            if args[0] == "rev-parse":
                return "c" * 40
            if args[0] == "ls-tree":
                return ""
            if args[0] in {"hash-object", "write-tree", "commit-tree"}:
                return next(outputs)
            return ""

        with patch.object(mutation, "ROOT", root), patch.object(mutation, "git", side_effect=fake_git) as git_call, \
             patch.object(mutation, "check_ids") as check_ids:
            info = mutation.make_job(output, REVISION, PACKAGE, BASELINE, [[self.first], [self.second]])
        self.assertEqual(info["source"], REVISION)
        self.assertEqual(info["package"], PACKAGE)
        self.assertEqual(info["count"], 2)
        self.assertEqual(info["shards"], [[self.first], [self.second]])
        self.assertEqual(info["tree"], "c" * 40)
        self.assertTrue((output / "info.json").is_file())
        check_ids.assert_called_once_with([self.first, self.second], REVISION, PACKAGE)
        self.assertFalse(any(call_.args and call_.args[0] == "push" for call_ in git_call.call_args_list))

    def test_snapshot_rejects_duplicate_and_empty_shards_before_git(self) -> None:
        output = self.root / "snapshot-errors"
        output.mkdir()
        with patch.object(mutation, "check_ids") as check_ids, patch.object(mutation, "git") as git_call:
            with self.assertRaisesRegex(ValueError, "duplicate shard"):
                mutation.make_job(output, REVISION, PACKAGE, BASELINE, [[self.first], [self.first]])
            with self.assertRaisesRegex(ValueError, "nonempty shards"):
                mutation.make_job(output, REVISION, PACKAGE, BASELINE, [[self.first], []])
        check_ids.assert_not_called()
        git_call.assert_not_called()

    def test_failed_preflight_does_not_create_run_directory(self) -> None:
        args = namespace(self.root)
        with patch.object(mutation.route, "working_tree_dirty", return_value=False), \
             patch.object(mutation.route, "resolve_commit", return_value=REVISION), \
             patch.object(mutation.route, "read_ids", return_value=[self.first]), \
             patch.object(mutation.worker, "load_baseline", return_value=BASELINE), \
             patch.object(mutation, "prior_results", return_value=set()), \
             patch.object(mutation.route, "load_durations", return_value={}), \
             patch.object(mutation.route, "build_plan", return_value={"executor": "local",
                 "estimated_seconds": 1, "shards": [{"ids": [self.first]}]}), \
             patch.object(mutation, "check_ids", side_effect=ValueError("stale mutation offset")):
            with self.assertRaisesRegex(ValueError, "stale mutation offset"):
                mutation.run(args)
        self.assertFalse(args.dir.exists())


if __name__ == "__main__":
    unittest.main()
