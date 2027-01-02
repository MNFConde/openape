"""Offline unit tests for mutation_route.py; uses temporary Git repositories without Cargo."""

from __future__ import annotations

import importlib.util
import json
from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("mutation_route.py")
SPEC = importlib.util.spec_from_file_location("mutation_route", SCRIPT)
route = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(route)


def mid(path: str, suffix: str = "x") -> str:
    return json.dumps([path, "symbol", "op", 1, 2, "a", suffix], separators=(",", ":"))


def temporary_directory():
    scratch = Path("tmp/p10cloud/route")
    scratch.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(dir=scratch)


def git(repo: Path, *args: str) -> str:
    result = subprocess.run(["git", "-C", str(repo), *args], check=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    return result.stdout.strip()


def git_repo(parent: Path) -> tuple[Path, str]:
    repo = parent / "repo"
    repo.mkdir()
    git(repo, "init", "-q")
    git(repo, "config", "user.email", "route-test@example.invalid")
    git(repo, "config", "user.name", "route test")
    (repo / "old.rs").write_text("one\n", encoding="utf-8")
    git(repo, "add", "old.rs")
    git(repo, "commit", "-qm", "base")
    base = git(repo, "rev-parse", "HEAD")
    os.rename(repo / "old.rs", repo / "new.rs")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "rename")
    return repo, base


class MutationRouteTests(unittest.TestCase):
    def test_reads_jsonl_and_json_array_preserving_raw_id(self):
        ids = [mid("crates/a/src/lib.rs"), mid("crates/b/src/main.rs")]
        with temporary_directory() as directory:
            path = Path(directory) / "ids"
            path.write_text("\n".join(ids) + "\n", encoding="utf-8")
            self.assertEqual(route.read_ids(path), ids)
            path.write_text(json.dumps(ids), encoding="utf-8")
            self.assertEqual(route.read_ids(path), ids)
            path.write_text(ids[0] + "\n", encoding="utf-8")
            self.assertEqual(route.read_ids(path), [ids[0]])

    def test_rejects_bad_or_duplicate_ids_and_unsafe_paths(self):
        for raw in ('["crates/a/src/lib.rs"]', '{}', '[]', '["/absolute.rs"]', '["../escape.rs"]', '["bad\\path.rs"]'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                route._json_array_id(raw)
        with temporary_directory() as directory:
            path = Path(directory) / "ids"
            item = mid("crates/a/src/lib.rs")
            path.write_text(item + "\n" + item + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "duplicate"):
                route.read_ids(path)

    def test_git_diff_name_only_z_is_mapped(self):
        with temporary_directory() as directory:
            repo, base = git_repo(Path(directory))
            paths = route.git_changed_paths(repo, base, "HEAD")
            self.assertEqual(paths, {"old.rs", "new.rs"})

    def test_git_revision_options_are_rejected_and_dirty_default_head_is_rejected(self):
        with temporary_directory() as directory:
            root = Path(directory)
            repo, base = git_repo(root)
            with self.assertRaises(subprocess.CalledProcessError):
                route.resolve_commit(repo, "--help")

            ids_path = root / "ids.jsonl"
            ids_path.write_text(mid("crates/a/src/lib.rs") + "\n", encoding="utf-8")
            (repo / "tracked.rs").write_text("dirty\n", encoding="utf-8")
            stdout = io.StringIO()
            with redirect_stdout(stdout):
                result = route.main([str(ids_path), "--repo", str(repo), "--base", base])
            self.assertEqual(result, 2)
            self.assertEqual(stdout.getvalue(), "")

            # An explicit commit head makes the committed comparison unambiguous.
            output = io.StringIO()
            with redirect_stdout(output):
                result = route.main([str(ids_path), "--repo", str(repo), "--base", base,
                                     "--head", "HEAD", "--source-revision", "HEAD"])
            self.assertEqual(result, 0)

    def test_source_revision_must_match_actual_head(self):
        with temporary_directory() as directory:
            root = Path(directory)
            repo, base = git_repo(root)
            ids_path = root / "ids.jsonl"
            ids_path.write_text(mid("crates/a/src/lib.rs") + "\n", encoding="utf-8")
            stdout = io.StringIO()
            with redirect_stdout(stdout):
                result = route.main([str(ids_path), "--repo", str(repo), "--base", base,
                                     "--head", base, "--source-revision", "HEAD"])
            self.assertEqual(result, 2)
            self.assertEqual(stdout.getvalue(), "")

    def test_incremental_exact_and_conservative_package_expansion(self):
        ids = [mid("crates/a/src/lib.rs"), mid("crates/a/src/other.rs"), mid("crates/b/src/lib.rs")]
        exact, exact_info = route.route_ids(ids, {"crates/a/src/lib.rs"}, conservative=False)
        broad, broad_info = route.route_ids(ids, {"crates/a/src/lib.rs"}, conservative=True)
        self.assertEqual(exact, [ids[0]])
        self.assertEqual(exact_info["mode"], "incremental")
        self.assertEqual(broad, ids[:2])
        self.assertEqual(broad_info["mode"], "incremental-conservative")
        same_package, _ = route.route_ids(
            ids, {"crates/a/src/lib.rs", "crates/a/src/other.rs"}, conservative=True)
        self.assertEqual(same_package, ids[:2])

    def test_unknown_scope_and_unmatched_diff_fall_back_to_full(self):
        ids = [mid("crates/a/src/lib.rs"), mid("crates/b/src/lib.rs")]
        selected, info = route.route_ids(ids, {"Cargo.toml"})
        self.assertEqual(selected, ids)
        self.assertEqual(info["mode"], "full-fallback")
        selected, info = route.route_ids(ids, {"crates/z/src/new.rs"}, conservative=False)
        self.assertEqual(selected, ids)
        self.assertEqual(info["fallback"], "changed paths matched no mutation source")
        selected, info = route.route_ids(ids, None)
        self.assertEqual(selected, ids)
        self.assertEqual(info["mode"], "full-fallback")

    def test_full_mode_and_completed_exclusion(self):
        ids = [mid("crates/a/src/lib.rs"), mid("crates/b/src/lib.rs")]
        plan = route.build_plan(ids, {"crates/a/src/lib.rs"}, full=True, completed={ids[1]}, shards=1)
        self.assertEqual(plan["route"]["mode"], "full")
        self.assertEqual(plan["completed_excluded"], 1)
        self.assertEqual(plan["shards"][0]["ids"], [ids[0]])
        with self.assertRaisesRegex(ValueError, "absent"):
            route.build_plan(ids, None, full=True, completed={mid("crates/c/src/x.rs")})

    def test_duration_estimates_and_default_thirty_minute_shard_count(self):
        ids = [mid("crates/a/src/lib.rs", str(n)) for n in range(3)]
        durations = {ids[0]: 1200, "crates/a/src/lib.rs": 600}
        self.assertEqual(route.estimate_seconds(ids[0], durations, 1), 1200)
        self.assertEqual(route.estimate_seconds(ids[1], durations, 1), 600)
        shards = route.balanced_shards(ids, durations, budget_minutes=30, fallback_seconds=600)
        self.assertEqual(len(shards), 2)
        self.assertCountEqual([item for shard in shards for item in shard], ids)

    def test_executor_uses_unsplit_estimate_startup_full_and_resumed_elapsed(self):
        ids = [mid(f"crates/a/src/{n}.rs") for n in range(4)]
        durations = dict.fromkeys(ids, 500)
        plan = route.build_plan(ids, None, full=False, durations=durations, shards=4,
                                budget_minutes=30, startup_seconds=1000)
        self.assertEqual(plan["executor"], "actions")
        self.assertEqual(plan["executor_reason"], "estimated runtime plus startup exceeds budget")
        full = route.build_plan(ids, None, full=True, durations=dict.fromkeys(ids, 1), shards=4)
        self.assertEqual(full["executor"], "actions")
        resumed = route.build_plan(ids, None, full=False, completed=set(ids[:3]),
                                   durations=dict.fromkeys(ids, 1), shards=1,
                                   elapsed_seconds=1801)
        self.assertEqual(resumed["executor"], "actions")
        self.assertEqual(resumed["executor_reason"], "resumed elapsed runtime exceeds budget")
        local = route.build_plan(ids, None, full=False, durations=dict.fromkeys(ids, 1), shards=1)
        self.assertEqual(local["executor"], "local")

    def test_non_finite_estimates_and_threshold_inputs_are_rejected(self):
        item = mid("crates/a/src/lib.rs")
        for bad in (float("nan"), float("inf"), float("-inf")):
            with self.subTest(value=bad), self.assertRaises(ValueError):
                route.balanced_shards([item], {item: bad})
            with self.subTest(startup=bad), self.assertRaises(ValueError):
                route.build_plan([item], None, full=True, startup_seconds=bad)
            with self.subTest(elapsed=bad), self.assertRaises(ValueError):
                route.build_plan([item], None, full=True, elapsed_seconds=bad)
        with self.assertRaises(ValueError):
            route.build_plan([item], None, full=True, budget_minutes=float("nan"))
        other = mid("crates/a/src/other.rs")
        with self.assertRaisesRegex(ValueError, "total estimated runtime"):
            route.build_plan([item, other], None, full=True, durations={item: 1e308, other: 1e308})
        with temporary_directory() as directory:
            path = Path(directory) / "durations.json"
            path.write_text(json.dumps({item: float("inf")}), encoding="utf-8")
            with self.assertRaises(ValueError):
                route.load_durations(path)

    def test_lpt_shards_balance_by_estimated_runtime_and_preserve_raw_ids(self):
        ids = [mid(f"crates/a/src/{n}.rs") for n in range(5)]
        weights = dict(zip(ids, [90, 80, 30, 20, 10]))
        shards = route.balanced_shards(ids, weights, shards=2)
        totals = [sum(weights[item] for item in shard) for shard in shards]
        self.assertEqual(sorted(totals), [110, 120])
        self.assertCountEqual([item for shard in shards for item in shard], ids)

    def test_empty_input_has_no_shards_and_invalid_bounds_rejected(self):
        self.assertEqual(route.balanced_shards([], {}, budget_minutes=30), [])
        for count in (0, 257):
            with self.assertRaises(ValueError):
                route.balanced_shards([], {}, shards=count)
        with self.assertRaises(ValueError):
            route.balanced_shards([mid("crates/a/src/lib.rs")], {}, shards=0)
        with self.assertRaises(ValueError):
            route.balanced_shards([], {}, budget_minutes=0)

    def test_checkpoint_round_trip_and_atomic_replace(self):
        item = mid("crates/a/src/lib.rs")
        ids = [item, mid("crates/b/src/lib.rs")]
        with temporary_directory() as directory:
            path = Path(directory) / "state.json"
            route.write_checkpoint(path, ids, "source-rev-1", {item}, 1801.5)
            self.assertEqual(route.load_checkpoint(path, ids, "source-rev-1"), ({item}, 1801.5))
            with self.assertRaisesRegex(ValueError, "revision"):
                route.load_checkpoint(path, ids, "source-rev-2")
            with self.assertRaisesRegex(ValueError, "ID set"):
                route.load_checkpoint(path, ids[:1], "source-rev-1")
            with self.assertRaisesRegex(ValueError, "ID set"):
                route.load_checkpoint(path, [ids[0], mid("crates/c/src/new.rs")], "source-rev-1")
            path.write_text(json.dumps({"completed": [item]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "unbound"):
                route.load_checkpoint(path, ids, "source-rev-1")
            self.assertFalse(list(Path(directory).glob("*.tmp")))

    def test_plan_output_is_atomic(self):
        with temporary_directory() as directory:
            path = Path(directory) / "plan.json"
            path.write_text("old complete file\n", encoding="utf-8")
            route._atomic_write(path, '{"complete": true}\n')
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"complete": True})
            self.assertFalse(list(Path(directory).glob("plan.json.*.tmp")))

    def test_cli_checkpoint_resume_routes_over_budget_elapsed_to_actions(self):
        ids = [mid("crates/a/src/lib.rs"), mid("crates/b/src/lib.rs")]
        with temporary_directory() as directory:
            root = Path(directory)
            ids_path = root / "ids.jsonl"
            checkpoint = root / "checkpoint.json"
            ids_path.write_text("\n".join(ids) + "\n", encoding="utf-8")
            repo, _ = git_repo(root)
            source_revision = git(repo, "rev-parse", "HEAD")
            first_output = io.StringIO()
            with redirect_stdout(first_output):
                self.assertEqual(route.main([str(ids_path), "--repo", str(repo),
                                             "--source-revision", source_revision,
                                             "--checkpoint", str(checkpoint), "--full"]), 0)
            self.assertEqual(json.loads(first_output.getvalue())["executor"], "actions")
            second_output = io.StringIO()
            with redirect_stdout(second_output):
                self.assertEqual(route.main([str(ids_path), "--repo", str(repo),
                                             "--source-revision", source_revision,
                                             "--resume", str(checkpoint), "--elapsed-seconds", "1801"]), 0)
            result = json.loads(second_output.getvalue())
            self.assertEqual(result["executor"], "actions")
            self.assertEqual(result["executor_reason"], "resumed elapsed runtime exceeds budget")


if __name__ == "__main__":
    unittest.main()
