"""Self-contained offline tests for mutation receipt verification."""
from __future__ import annotations

import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mutation_receive as receive

TEMP_ROOT = Path(__file__).resolve().parents[1] / "tmp/p10cloud/receive"
RUN_SHA = "a" * 40
BASELINE = ["src/lib.rs::tests::works"]
PACKAGE = "sample"


def dump(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")


def passed_tests() -> dict:
    return {"counts": [1, 0, 0], "passed": BASELINE, "failed": [], "ignored": [],
            "targets": [{"target": "src/lib.rs", "counts": [1, 0, 0],
                         "passed": BASELINE, "failed": [], "ignored": []}]}


def killed_tests() -> dict:
    return {"counts": [0, 1, 0], "passed": [], "failed": BASELINE, "ignored": [],
            "targets": [{"target": "src/lib.rs", "counts": [0, 1, 0],
                         "passed": [], "failed": BASELINE, "ignored": []}]}


class MutationReceiveSelfContainedTests(unittest.TestCase):
    def setUp(self) -> None:
        TEMP_ROOT.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix="receiver-test-", dir=TEMP_ROOT)
        self.base = Path(self.temp.name)
        self.repo = self.base / "source"
        self.repo.mkdir()
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(["git", "-C", str(self.repo), "config", "user.name", "Offline Test"], check=True)
        subprocess.run(["git", "-C", str(self.repo), "config", "user.email", "offline@example.invalid"], check=True)
        (self.repo / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/sample"]\n', encoding="utf-8")
        source_path = self.repo / "crates/sample/src/lib.rs"
        source_path.parent.mkdir(parents=True)
        self.source = b"pub fn value() -> i32 { 7 }\n"
        source_path.write_bytes(self.source)
        (self.repo / "crates/sample/Cargo.toml").write_text(
            '[package]\nname = "sample"\nversion = "0.1.0"\nedition = "2021"\n', encoding="utf-8")
        subprocess.run(["git", "-C", str(self.repo), "add", "Cargo.toml", "crates/sample/Cargo.toml",
                        "crates/sample/src/lib.rs"], check=True)
        subprocess.run(["git", "-C", str(self.repo), "commit", "-qm", "receiver fixture"], check=True)
        self.source_revision = subprocess.check_output(
            ["git", "-C", str(self.repo), "rev-parse", "HEAD"], text=True).strip()

        self.ids = []
        start = self.source.index(b"7")
        for index in range(4):
            self.ids.append(json.dumps(["crates/sample/src/lib.rs", f"sample::module{index}",
                                        f"case{index}", start, start + 1, "7", str(index + 8)],
                                       separators=(",", ":")))
        self.directory = self.base / "case"
        self.directory.mkdir()
        dump(self.directory / "info.json", {"sha": RUN_SHA, "source": self.source_revision,
             "shards": [self.ids], "baseline": BASELINE, "package": PACKAGE})
        (self.directory / "id").write_text("123456789\n", encoding="ascii")
        self.artifact = self.directory / "artifacts/0"
        self.artifact.mkdir(parents=True)
        self.write_legacy_artifact(["KILLED", "SURVIVED", "INVALID", "TIMEOUT"], survived_attempts=2)

    def tearDown(self) -> None:
        self.temp.cleanup()

    def point_row(self, raw_id: str, status: str, *, survived_attempts: int = 1) -> dict:
        start = self.source.index(b"7")
        replacement = json.loads(raw_id)[-1].encode()
        mutant = self.source[:start] + replacement + self.source[start + 1:]
        if status == "KILLED":
            tests = killed_tests()
            command = {"status": "KILLED", "code": 101, "seconds": 0.1, "tests": tests}
            attempts = [{"status": "KILLED", "tests": tests, "commands": [command]},
                        {"status": "KILLED", "tests": tests, "commands": [command]}]
            failed = BASELINE
        elif status == "SURVIVED":
            tests = passed_tests()
            command = {"status": "SURVIVED", "code": 0, "seconds": 0.1, "tests": tests}
            attempts = [{"status": "SURVIVED", "tests": tests, "commands": [command]}
                        for _ in range(survived_attempts)]
            failed = []
        else:
            attempts = []
            failed = []
        return {"id": raw_id, "status": status, "source_sha256": hashlib.sha256(self.source).hexdigest(),
                "mutant_sha256": hashlib.sha256(mutant).hexdigest(), "attempts": attempts,
                "failed": failed, "compiler_codes": [], "error_summary": []}

    def write_legacy_artifact(self, states: list[str], *, survived_attempts: int = 1,
                              complete: bool | None = None) -> None:
        control = {"status": "SURVIVED", "counts": [1, 0, 0], "passed": BASELINE,
                   "ignored": [], "target_count": 1}
        dump(self.artifact / "control.json", control)
        counts = {status: states.count(status) for status in
                  ("ERROR", "INVALID", "KILLED", "SURVIVED", "TIMEOUT", "UNSTABLE")}
        if complete is None:
            complete = not any(counts[s] for s in ("ERROR", "INVALID", "TIMEOUT", "UNSTABLE"))
        dump(self.artifact / "summary.json", {"schema": "openape-desktop-source-worker-v2",
             "package": PACKAGE, "source_sha256": receive.package_source_digest(self.repo, self.source_revision, PACKAGE),
             "baseline_count": 1, "requested": len(self.ids), "counts": counts, "complete": complete})
        for raw_id, status in zip(self.ids, states):
            name = receive.sha256(raw_id.encode()) + ".json"
            dump(self.artifact / "points" / name,
                 self.point_row(raw_id, status, survived_attempts=survived_attempts))
        self.refresh_marker()

    def refresh_marker(self) -> None:
        files = {}
        for path in sorted(self.artifact.rglob("*")):
            if path.is_file() and path.name != ".download-verified.json":
                files[path.relative_to(self.artifact).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
        dump(self.artifact / ".download-verified.json", {"artifact_id": 7,
             "artifact_name": f"p10-mutation-{RUN_SHA}-shard-0", "digest": "sha256:" + "b" * 64,
             "files": files, "run_sha": RUN_SHA, "shard": 0, "size_in_bytes": 1024})

    def as_worker_v1(self, *, missing_last: bool = False) -> None:
        digest = receive.full_tree_digest(self.repo, self.source_revision)
        baseline_hash = receive.baseline_digest(BASELINE)
        controls = {"schema": "openape-mutation-worker-v1", "package": PACKAGE,
                    "source_digest": digest, "baseline_digest": baseline_hash,
                    "baseline_count": 1, "examples": False, "passed": BASELINE,
                    "counts": [1, 0, 0], "targets": [{"target": "src/lib.rs", "counts": [1, 0, 0],
                    "passed": BASELINE, "failed": []}]}
        dump(self.artifact / "control.json", controls)
        states = ["KILLED", "SURVIVED", "INVALID", "TIMEOUT"]
        counts = {status: states.count(status) for status in
                  ("ERROR", "INVALID", "KILLED", "SURVIVED", "TIMEOUT", "UNSTABLE")}
        if missing_last:
            name = receive.sha256(self.ids[-1].encode()) + ".json"
            (self.artifact / "points" / name).unlink()
            counts["TIMEOUT"] -= 1
        complete = not missing_last and not any(counts[s] for s in ("ERROR", "INVALID", "TIMEOUT", "UNSTABLE"))
        dump(self.artifact / "summary.json", {"schema": "openape-mutation-worker-v1", "package": PACKAGE,
             "source_digest": digest, "baseline_digest": baseline_hash, "baseline_count": 1,
             "examples": False, "requested": len(self.ids), "completed": len(self.ids) - int(missing_last),
             "counts": counts, "budget_exhausted": missing_last, "complete": complete})
        for path in (self.artifact / "points").glob("*.json"):
            row = json.loads(path.read_text(encoding="utf-8"))
            row.update(schema="openape-mutation-worker-v1", package=PACKAGE,
                       source_digest=digest, baseline_digest=baseline_hash)
            row.pop("failed", None)
            dump(path, row)
        self.refresh_marker()

    def run_local(self) -> dict:
        return receive.verify_local_receipts(self.directory, self.repo)

    def test_legacy_digest_orders_components_before_filename_extensions(self):
        # Path ordering used by the original worker puts lib/a.rs before lib.rs.
        nested = self.repo / "crates/sample/src/lib/a.rs"
        nested.parent.mkdir()
        nested.write_bytes(b"// nested")
        subprocess.run(["git", "-C", str(self.repo), "add", "."], check=True)
        subprocess.run(["git", "-C", str(self.repo), "commit", "-qm", "nested"], check=True)
        expected = hashlib.sha256()
        for name in ("crates/sample/src/lib/a.rs", "crates/sample/src/lib.rs"):
            expected.update(len(name).to_bytes(4, "big") + name.encode() + (self.repo / name).read_bytes())
        self.assertEqual(receive.package_source_digest(self.repo, "HEAD", PACKAGE), expected.hexdigest())

    def test_legacy_two_survived_attempts_and_exceptional_incomplete_summary(self) -> None:
        result = self.run_local()
        self.assertEqual(result["exit_code"], 3)
        completed = json.loads((self.directory / "completed.json").read_text(encoding="utf-8"))
        pending = json.loads((self.directory / "pending.json").read_text(encoding="utf-8"))
        self.assertEqual(completed, self.ids[:2])
        self.assertEqual(pending, self.ids[2:])
        report = json.loads((self.directory / "report.json").read_text(encoding="utf-8"))
        self.assertEqual(report["shards"]["0"]["counts"],
                         {"INVALID": 1, "KILLED": 1, "SURVIVED": 1, "TIMEOUT": 1})

    def test_legacy_complete_false_with_only_resolved_points_is_rejected(self) -> None:
        self.write_legacy_artifact(["KILLED", "SURVIVED", "SURVIVED", "KILLED"], complete=False)
        result = self.run_local()
        self.assertEqual(result["exit_code"], 3)
        self.assertEqual(json.loads((self.directory / "completed.json").read_text()), [])
        self.assertEqual(json.loads((self.directory / "pending.json").read_text()), self.ids)

    def test_worker_v1_full_tree_and_budget_partial_point(self) -> None:
        self.as_worker_v1(missing_last=True)
        result = self.run_local()
        self.assertEqual(result["exit_code"], 3)
        self.assertEqual(json.loads((self.directory / "completed.json").read_text()), self.ids[:2])
        self.assertEqual(json.loads((self.directory / "pending.json").read_text()), self.ids[2:])

    def test_missing_shard_stays_pending_then_local_resume_completes(self) -> None:
        import shutil
        saved = self.base / "saved-artifact"
        shutil.copytree(self.artifact, saved)
        for path in sorted(self.artifact.rglob("*"), reverse=True):
            if path.is_file():
                path.unlink()
            elif path.is_dir():
                path.rmdir()
        self.artifact.rmdir()
        first = self.run_local()
        self.assertEqual(first["exit_code"], 3)
        self.assertEqual(json.loads((self.directory / "pending.json").read_text()), self.ids)
        shutil.copytree(saved, self.artifact)
        second = self.run_local()
        self.assertEqual(second["exit_code"], 3)
        self.assertEqual(json.loads((self.directory / "completed.json").read_text()), self.ids[:2])

    def test_marker_tamper_invalidates_shard(self) -> None:
        point = next((self.artifact / "points").glob("*.json"))
        point.write_text(point.read_text() + " ", encoding="utf-8")
        result = self.run_local()
        self.assertEqual(result["exit_code"], 3)
        self.assertEqual(json.loads((self.directory / "completed.json").read_text()), [])
        self.assertEqual(json.loads((self.directory / "pending.json").read_text()), self.ids)

    def test_concurrent_reentry_preserves_same_verified_result(self) -> None:
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(lambda _: self.run_local()["exit_code"], range(2)))
        self.assertEqual(results, [3, 3])
        self.assertEqual(json.loads((self.directory / "completed.json").read_text()), self.ids[:2])
        self.assertEqual(json.loads((self.directory / "pending.json").read_text()), self.ids[2:])


if __name__ == "__main__":
    unittest.main()
