#!/usr/bin/env python3
"""Download and verify P10 mutation receipts, then merge completed IDs."""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path, PurePosixPath
from typing import Any

REPOSITORY = "MNFConde/openape"
SHA_RE = re.compile(r"[0-9a-f]{40}\Z")
ARTIFACT_RE = re.compile(r"p10-mutation-([0-9a-f]{40})-shard-(0|[1-9][0-9]*)\Z")
POINT_STATUSES = {"KILLED", "SURVIVED", "INVALID", "UNSTABLE", "TIMEOUT", "ERROR", "NO_TESTS"}
RESOLVED = {"KILLED", "SURVIVED"}
MAX_ARCHIVE_BYTES = 64 * 1024 * 1024


class ReceiveError(ValueError):
    pass


def sha256(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def load_json(path: Path, label: str) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ReceiveError(f"cannot read {label} {path}: {exc}") from exc


def atomic_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, name = tempfile.mkstemp(prefix=path.name + ".", suffix=".partial", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as stream:
            json.dump(value, stream, ensure_ascii=False, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(name, path)
    finally:
        if os.path.exists(name):
            os.unlink(name)


def read_inputs(directory: Path) -> tuple[dict[str, Any], str, list[list[str]]]:
    info = load_json(directory / "info.json", "info.json")
    if not isinstance(info, dict):
        raise ReceiveError("info.json must be an object")
    for field in ("sha", "source"):
        if not isinstance(info.get(field), str) or not SHA_RE.fullmatch(info[field]):
            raise ReceiveError(f"info.json {field} must be a full lowercase commit SHA")
    if not isinstance(info.get("package"), str) or not info["package"].strip():
        raise ReceiveError("info.json package must be a non-empty string")
    baseline = info.get("baseline")
    if (not isinstance(baseline, list) or not baseline or
            any(not isinstance(item, str) or not item for item in baseline) or
            len(set(baseline)) != len(baseline)):
        raise ReceiveError("info.json baseline must be a non-empty unique test-name array")
    shards = info.get("shards")
    if not isinstance(shards, list) or not shards:
        raise ReceiveError("info.json shards must be a non-empty array")
    all_ids: set[str] = set()
    for n, ids in enumerate(shards):
        if not isinstance(ids, list) or any(not isinstance(item, str) or not item for item in ids):
            raise ReceiveError(f"shards[{n}] must be an array of original ID strings")
        if len(ids) != len(set(ids)):
            raise ReceiveError(f"shards[{n}] contains duplicate IDs")
        for raw in ids:
            mutation = parse_id(raw)
            if mutation["file"] == "":
                raise ReceiveError(f"invalid ID in shard {n}")
            if raw in all_ids:
                raise ReceiveError(f"ID assigned more than once: {raw}")
            all_ids.add(raw)
    try:
        run_id = (directory / "id").read_text(encoding="ascii").strip()
    except (OSError, UnicodeDecodeError) as exc:
        raise ReceiveError(f"cannot read id: {exc}") from exc
    if not run_id.isdecimal():
        raise ReceiveError("id must contain a decimal Actions run id")
    return info, run_id, shards


def parse_id(raw: str) -> dict[str, Any]:
    try:
        value = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ReceiveError(f"mutation ID is not JSON: {raw[:100]}") from exc
    if (not isinstance(value, list) or len(value) != 7 or not isinstance(value[0], str)
            or type(value[3]) is not int or type(value[4]) is not int
            or not isinstance(value[5], str) or not isinstance(value[6], str)
            or value[3] < 0 or value[4] <= value[3] or value[5] == value[6]):
        raise ReceiveError(f"mutation ID must be a valid original seven-field ID: {raw[:100]}")
    path = PurePosixPath(value[0])
    if path.is_absolute() or ".." in path.parts or "\\" in value[0] or not value[0].startswith("crates/"):
        raise ReceiveError(f"mutation ID source path is unsafe: {value[0]!r}")
    return {"file": value[0], "start": value[3], "end": value[4], "old": value[5].encode(), "new": value[6].encode()}


def git_bytes(repo: Path, revision: str, relative: str) -> bytes:
    try:
        result = subprocess.run(["git", "-C", str(repo), "show", f"{revision}:{relative}"],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise ReceiveError(f"cannot execute git for {revision}:{relative}: {exc}") from exc
    if result.returncode:
        detail = result.stderr.decode("utf-8", "replace").strip()
        raise ReceiveError(f"cannot read source commit file {relative}: {detail}")
    return result.stdout


def package_source_digest(repo: Path, revision: str, package: str) -> str:
    try:
        result = subprocess.run(["git", "-C", str(repo), "ls-tree", "-r", "-z", "--name-only", revision,
                                 "--", "crates/"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise ReceiveError(f"cannot execute git ls-tree: {exc}") from exc
    if result.returncode:
        raise ReceiveError(f"cannot enumerate package sources at {revision}")
    all_paths = [p.decode("utf-8") for p in result.stdout.split(b"\0") if p]
    package_roots = []
    for cargo in (path for path in all_paths if path.endswith("/Cargo.toml")):
        try:
            text = git_bytes(repo, revision, cargo).decode("utf-8")
        except UnicodeDecodeError:
            continue
        match = re.search(r'(?ms)^\[package\]\s*.*?^name\s*=\s*["\']([^"\']+)', text)
        if match and match.group(1) == package:
            package_roots.append(cargo[:-len("Cargo.toml")])
    if len(package_roots) != 1:
        raise ReceiveError(f"expected one crate root for package {package}, found {len(package_roots)}")
    root = package_roots[0]
    paths = sorted((p for p in all_paths if p.startswith(root) and p.endswith(".rs")), key=PurePosixPath)
    if not paths:
        raise ReceiveError(f"no Rust sources found for package {package}")
    digest = hashlib.sha256()
    for relative in paths:
        encoded = relative.encode()
        content = git_bytes(repo, revision, relative)
        digest.update(len(encoded).to_bytes(4, "big") + encoded + content)
    return digest.hexdigest()


def full_tree_digest(repo: Path, revision: str) -> str:
    """Match mutation_worker.tree_digest over tracked source files in the commit."""
    try:
        result = subprocess.run(["git", "-C", str(repo), "ls-tree", "-r", "-z", revision],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise ReceiveError(f"cannot execute git ls-tree: {exc}") from exc
    if result.returncode:
        raise ReceiveError(f"cannot enumerate source commit {revision}")
    skip = {".git", "target", "tmp", ".mutation", "__pycache__", ".pytest_cache", ".mypy_cache"}
    rows: list[tuple[str, str, str]] = []
    for entry in result.stdout.split(b"\0"):
        if not entry:
            continue
        try:
            metadata, encoded_path = entry.split(b"\t", 1)
            mode, kind, oid = metadata.decode("ascii").split()
            relative = encoded_path.decode("utf-8")
        except (ValueError, UnicodeDecodeError) as exc:
            raise ReceiveError("git returned malformed tree entry") from exc
        if kind != "blob" or mode == "120000" or any(part in skip for part in PurePosixPath(relative).parts):
            continue
        rows.append((relative, oid, mode))
    rows.sort(key=lambda row: row[0])
    try:
        blobs = subprocess.run(["git", "-C", str(repo), "cat-file", "--batch"],
                               input=("".join(oid + "\n" for _, oid, _ in rows)).encode("ascii"),
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise ReceiveError(f"cannot execute git cat-file --batch: {exc}") from exc
    if blobs.returncode:
        raise ReceiveError("cannot read tracked source blobs")
    cursor = 0
    digest = hashlib.sha256()
    for relative, oid, _mode in rows:
        newline = blobs.stdout.find(b"\n", cursor)
        if newline < 0:
            raise ReceiveError("git cat-file returned a truncated blob header")
        header = blobs.stdout[cursor:newline].split()
        if len(header) != 3 or header[0].decode("ascii", "replace") != oid or header[1] != b"blob":
            raise ReceiveError(f"git cat-file returned an unexpected blob for {relative}")
        try:
            size = int(header[2])
        except ValueError as exc:
            raise ReceiveError("git cat-file returned an invalid blob length") from exc
        start, end = newline + 1, newline + 1 + size
        if end >= len(blobs.stdout) or blobs.stdout[end:end + 1] != b"\n":
            raise ReceiveError(f"git cat-file returned a truncated blob for {relative}")
        content = blobs.stdout[start:end]
        name = relative.encode()
        digest.update(len(name).to_bytes(4, "big") + name + len(content).to_bytes(8, "big") + content)
        cursor = end + 1
    if cursor != len(blobs.stdout):
        raise ReceiveError("git cat-file returned trailing bytes")
    return digest.hexdigest()


def baseline_digest(names: list[str]) -> str:
    raw = (json.dumps(sorted(names), ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode()
    return sha256(raw)


def validate_receipt(root: Path, run_sha: str, shard: int, artifact_name: str) -> None:
    marker_path = root / ".download-verified.json"
    if root.is_symlink() or marker_path.is_symlink() or not marker_path.is_file():
        raise ReceiveError(f"shard {shard}: artifact directory/receipt is missing or linked")
    marker = load_json(marker_path, "download receipt")
    if (not isinstance(marker, dict) or marker.get("run_sha") != run_sha
            or marker.get("shard") != shard or marker.get("artifact_name") != artifact_name
            or type(marker.get("artifact_id")) is not int or marker["artifact_id"] <= 0
            or not isinstance(marker.get("digest"), str)
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", marker["digest"])
            or type(marker.get("size_in_bytes")) is not int or marker["size_in_bytes"] < 0):
        raise ReceiveError(f"shard {shard}: download receipt does not bind this run/artifact")
    files = marker.get("files")
    if (not isinstance(files, dict) or any(not isinstance(name, str) or not name
            or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)
            for name, digest in files.items())):
        raise ReceiveError(f"shard {shard}: receipt files must map safe names to SHA-256 digests")
    for name in files:
        member = PurePosixPath(name)
        if member.is_absolute() or ".." in member.parts or "\\" in name or member.as_posix() != name:
            raise ReceiveError(f"shard {shard}: unsafe receipt member path: {name!r}")
    actual: set[str] = set()
    for path in root.rglob("*"):
        rel = path.relative_to(root).as_posix()
        if rel == marker_path.name:
            continue
        if path.is_symlink():
            raise ReceiveError(f"shard {shard}: symlink in artifact: {rel}")
        if path.is_dir():
            continue
        if not path.is_file():
            raise ReceiveError(f"shard {shard}: non-file artifact entry: {rel}")
        actual.add(rel)
        expected = files.get(rel)
        if not isinstance(expected, str) or sha256(path.read_bytes()) != expected:
            raise ReceiveError(f"shard {shard}: receipt digest mismatch: {rel}")
    if actual != set(files):
        raise ReceiveError(f"shard {shard}: artifact files differ from receipt")


def verify_control(control: Any, baseline: list[str], shard: int, *, source_digest: str,
                   package: str) -> str:
    if not isinstance(control, dict):
        raise ReceiveError(f"shard {shard}: control must be an object")
    if control.get("schema") == "openape-mutation-worker-v1":
        expected_examples = any(name.startswith("examples/") or "::examples/" in name for name in baseline)
        targets = control.get("targets")
        if (control.get("package") != package or control.get("source_digest") != source_digest
                or control.get("baseline_count") != len(baseline)
                or control.get("baseline_digest") != baseline_digest(baseline)
                or control.get("examples") != expected_examples or control.get("passed") != baseline
                or control.get("counts") != [len(baseline), 0, 0] or not isinstance(targets, list)):
            raise ReceiveError(f"shard {shard}: worker control metadata/baseline mismatch")
        flat = [name for target in targets if isinstance(target, dict) for name in target.get("passed", [])]
        if sorted(flat) != sorted(baseline):
            raise ReceiveError(f"shard {shard}: control target breakdown differs from baseline")
        return "worker-v1"
    if (control.get("status") != "SURVIVED" or control.get("passed") != baseline
            or control.get("counts") != [len(baseline), 0, 0] or control.get("ignored") != []
            or not isinstance(control.get("target_count"), int) or control["target_count"] <= 0):
        raise ReceiveError(f"shard {shard}: legacy control baseline mismatch or failed control run")
    return "legacy-v2"


def verify_command(command: dict[str, Any], baseline: set[str]) -> tuple[set[str], set[str]]:
    tests = command.get("tests")
    if not isinstance(tests, dict) or tests.get("ignored") != []:
        raise ReceiveError("attempt has absent tests or ignored tests")
    passed, failed = tests.get("passed"), tests.get("failed")
    counts = tests.get("counts")
    if (not isinstance(passed, list) or not isinstance(failed, list)
            or any(not isinstance(name, str) for name in passed + failed)
            or not isinstance(counts, list) or counts != [len(passed), len(failed), 0]
            or len(set(passed + failed)) != len(passed + failed)):
        raise ReceiveError("attempt test lists/counts are inconsistent")
    if not set(passed + failed) <= baseline:
        raise ReceiveError("attempt contains test names absent from baseline")
    targets = tests.get("targets")
    if not isinstance(targets, list):
        raise ReceiveError("attempt target breakdown is missing")
    for field, names in (("passed", passed), ("failed", failed)):
        flattened = [name for target in targets if isinstance(target, dict) for name in target.get(field, [])]
        if sorted(flattened) != sorted(names):
            raise ReceiveError(f"attempt target breakdown disagrees with {field} names")
    status = command.get("status")
    code = command.get("code")
    expected = "KILLED" if failed else "SURVIVED"
    if status != expected or (status == "KILLED" and code != 101) or (status == "SURVIVED" and code != 0):
        raise ReceiveError("attempt command status/exit code does not match test evidence")
    seconds = command.get("seconds")
    if not isinstance(seconds, (int, float)) or isinstance(seconds, bool) or seconds < 0:
        raise ReceiveError("attempt command duration is invalid")
    return set(passed), set(failed)


def verify_point(row: Any, raw_id: str, source: bytes, baseline: list[str], *,
                 schema: str, package: str, source_digest: str) -> str:
    if not isinstance(row, dict) or row.get("id") != raw_id:
        raise ReceiveError("point ID differs from requested ID")
    if schema == "worker-v1":
        if (row.get("schema") != "openape-mutation-worker-v1" or row.get("package") != package
                or row.get("source_digest") != source_digest
                or row.get("baseline_digest") != baseline_digest(baseline)):
            raise ReceiveError("worker point schema/package/source/baseline binding mismatch")
    elif row.get("schema") is not None:
        raise ReceiveError("legacy point unexpectedly uses a worker schema")
    mutation = parse_id(raw_id)
    start, end, old, new = mutation["start"], mutation["end"], mutation["old"], mutation["new"]
    if end > len(source) or source[start:end] != old:
        raise ReceiveError("mutation old bytes do not match the source commit")
    expected_mutant = sha256(source[:start] + new + source[end:])
    if row.get("source_sha256") != sha256(source) or row.get("mutant_sha256") != expected_mutant:
        raise ReceiveError("point source/mutant SHA-256 does not match source commit bytes")
    status = row.get("status")
    attempts = row.get("attempts")
    if not isinstance(status, str) or status not in POINT_STATUSES or not isinstance(attempts, list):
        raise ReceiveError("point status or attempts are malformed")
    if status in RESOLVED:
        if status == "KILLED":
            if len(attempts) != 2:
                raise ReceiveError("KILLED point lacks repeat confirmation")
            failed_sets = []
            for attempt in attempts:
                if not isinstance(attempt, dict) or attempt.get("status") != "KILLED":
                    raise ReceiveError("KILLED attempt status mismatch")
                commands = attempt.get("commands")
                if not isinstance(commands, list) or not commands:
                    raise ReceiveError("KILLED attempt commands are missing")
                command_failed: set[str] = set()
                for command in commands:
                    _, failures = verify_command(command, set(baseline))
                    command_failed |= failures
                declared = attempt.get("tests", {}).get("failed") if isinstance(attempt.get("tests"), dict) else None
                if sorted(command_failed) != declared:
                    raise ReceiveError("attempt failure list differs from command output")
                failed_sets.append(command_failed)
            if not failed_sets[0] or failed_sets[0] != failed_sets[1]:
                raise ReceiveError("KILLED failures are empty or unstable")
            if schema == "legacy-v2" and sorted(failed_sets[0]) != row.get("failed"):
                raise ReceiveError("KILLED failures differ from legacy point summary")
        else:
            if not 1 <= len(attempts) <= 2:
                raise ReceiveError("SURVIVED point must have one or two complete attempts")
            for attempt in attempts:
                if not isinstance(attempt, dict) or attempt.get("status") != "SURVIVED":
                    raise ReceiveError("SURVIVED attempt status mismatch")
                commands = attempt.get("commands")
                if not isinstance(commands, list) or not commands:
                    raise ReceiveError("SURVIVED commands are missing")
                seen: set[str] = set()
                for command in commands:
                    passed, failed = verify_command(command, set(baseline))
                    if failed or seen & passed:
                        raise ReceiveError("SURVIVED command evidence conflicts or repeats tests")
                    seen |= passed
                if seen != set(baseline):
                    raise ReceiveError("SURVIVED attempt does not cover the full baseline")
            if schema == "legacy-v2" and row.get("failed") != []:
                raise ReceiveError("legacy SURVIVED point has a non-empty failure list")
    return status


def gh_json(gh: str, endpoint: str) -> Any:
    try:
        result = subprocess.run([gh, "api", endpoint], stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise ReceiveError(f"cannot execute {gh}: {exc}") from exc
    if result.returncode:
        raise ReceiveError(f"gh api failed ({result.returncode}): {result.stderr.decode('utf-8', 'replace').strip()}")
    try:
        return json.loads(result.stdout)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ReceiveError("gh returned invalid JSON") from exc


def download(gh: str, run_id: str, run_sha: str, shards: list[list[str]], root: Path) -> dict[int, str]:
    run = gh_json(gh, f"repos/{REPOSITORY}/actions/runs/{run_id}")
    if not isinstance(run, dict) or run.get("head_sha") != run_sha:
        raise ReceiveError("Actions run head_sha differs from info.json sha")
    artifacts: dict[int, dict[str, Any]] = {}
    seen_ids: set[int] = set()
    seen_names: set[str] = set()
    total: int | None = None
    listed = 0
    for page in range(1, 10001):
        data = gh_json(gh, f"repos/{REPOSITORY}/actions/runs/{run_id}/artifacts?per_page=100&page={page}")
        batch = data.get("artifacts") if isinstance(data, dict) else None
        count = data.get("total_count") if isinstance(data, dict) else None
        if not isinstance(batch, list) or type(count) is not int or count < 0:
            raise ReceiveError("invalid artifact listing response")
        if total is None:
            total = count
        elif total != count:
            raise ReceiveError("artifact count changed during pagination")
        for item in batch:
            if not isinstance(item, dict) or type(item.get("id")) is not int or not isinstance(item.get("name"), str):
                raise ReceiveError("invalid artifact listing row")
            if item["id"] in seen_ids or item["name"] in seen_names:
                raise ReceiveError(f"duplicate artifact id/name: {item['name']}")
            seen_ids.add(item["id"])
            seen_names.add(item["name"])
            match = ARTIFACT_RE.fullmatch(item["name"])
            if match:
                sha, n = match.groups()
                index = int(n)
                if sha != run_sha or index >= len(shards) or index in artifacts:
                    raise ReceiveError(f"unexpected or duplicate mutation artifact: {item['name']}")
                artifacts[index] = item
        listed += len(batch)
        if listed == total:
            break
        if not batch:
            raise ReceiveError(f"artifact pagination ended early at page {page}")
    else:
        raise ReceiveError("artifact pagination exceeded 10000 pages")
    if total is None or listed != total:
        raise ReceiveError(f"artifact pagination count mismatch: got {listed}, expected {total}")
    result = {}
    root.mkdir(parents=True, exist_ok=True)
    for n, artifact in artifacts.items():
        size = artifact.get("size_in_bytes")
        digest = artifact.get("digest")
        if (type(size) is not int or size < 0 or size > MAX_ARCHIVE_BYTES
                or not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest)
                or type(artifact.get("id")) is not int or artifact["id"] <= 0):
            raise ReceiveError(f"invalid archive metadata for shard {n}")
        # Use the established downloader for ZIP safety and atomic extraction semantics.
        workflow_dir = Path(__file__).resolve().parents[1] / "tmp/p10cloud/workflow"
        sys.path.insert(0, str(workflow_dir))
        try:
            import download as downloader
            result[n] = downloader.install_artifact(gh, artifact, run_sha, n, root, MAX_ARCHIVE_BYTES, 128 * 1024 * 1024)
        except Exception as exc:
            raise ReceiveError(f"artifact download failed for shard {n}: {exc}") from exc
        finally:
            if str(workflow_dir) in sys.path:
                sys.path.remove(str(workflow_dir))
            sys.modules.pop("download", None)
    return result


def _verify_local_receipts(directory: Path, repo: Path) -> dict[str, Any]:
    directory = directory.resolve()
    info, run_id, shards = read_inputs(directory)
    legacy_digest = package_source_digest(repo, info["source"], info["package"])
    worker_digest = full_tree_digest(repo, info["source"])
    baseline = info["baseline"]
    completed: list[str] = []
    pending: list[str] = []
    report: dict[str, Any] = {"run_id": run_id, "run_sha": info["sha"], "source": info["source"],
                              "package": info["package"], "shards": {}, "errors": []}
    artifacts_root = directory / "artifacts"
    for n, ids in enumerate(shards):
        artifact_name = f"p10-mutation-{info['sha']}-shard-{n}"
        root = artifacts_root / str(n)
        if not root.is_dir():
            pending.extend(ids)
            report["shards"][str(n)] = {"status": "missing", "completed": 0, "pending": len(ids)}
            continue
        try:
            validate_receipt(root, info["sha"], n, artifact_name)
            control = load_json(root / "control.json", "control.json")
            schema = "worker-v1" if isinstance(control, dict) and control.get("schema") == "openape-mutation-worker-v1" else "legacy-v2"
            expected_source_digest = worker_digest if schema == "worker-v1" else legacy_digest
            verify_control(control, baseline, n, source_digest=expected_source_digest, package=info["package"])
            summary = load_json(root / "summary.json", "summary.json")
            if schema == "worker-v1":
                if (not isinstance(summary, dict) or summary.get("schema") != "openape-mutation-worker-v1"
                        or summary.get("requested") != len(ids) or summary.get("package") != info["package"]
                        or summary.get("source_digest") != expected_source_digest
                        or summary.get("baseline_digest") != baseline_digest(baseline)
                        or summary.get("baseline_count") != len(baseline)):
                    raise ReceiveError(f"shard {n}: worker summary is unbound or malformed")
            elif (not isinstance(summary, dict) or summary.get("schema") != "openape-desktop-source-worker-v2"
                    or type(summary.get("complete")) is not bool or summary.get("requested") != len(ids)
                    or summary.get("package") != info["package"] or summary.get("source_sha256") != expected_source_digest):
                raise ReceiveError(f"shard {n}: legacy summary is malformed or bound to another source/package")
            points_dir = root / "points"
            expected_names = {sha256(raw.encode()) + ".json" for raw in ids}
            actual_names = {p.name for p in points_dir.glob("*.json")} if points_dir.is_dir() else set()
            if (not actual_names <= expected_names or (schema == "legacy-v2" and actual_names != expected_names)):
                raise ReceiveError(f"shard {n}: point files include foreign IDs or omit legacy IDs")
            statuses: Counter[str] = Counter()
            for raw in ids:
                path = points_dir / (sha256(raw.encode()) + ".json")
                if not path.is_file():
                    pending.append(raw)
                    continue
                try:
                    mutation = parse_id(raw)
                    source_bytes = git_bytes(repo, info["source"], mutation["file"])
                    status = verify_point(load_json(path, "point"), raw, source_bytes, baseline,
                                          schema=schema, package=info["package"], source_digest=expected_source_digest)
                except (ReceiveError, OSError, TypeError, KeyError, AttributeError) as exc:
                    report["errors"].append(f"shard {n}: {exc}")
                    pending.append(raw)
                    continue
                statuses[status] += 1
                if status in RESOLVED:
                    completed.append(raw)
                else:
                    pending.append(raw)
            counts = summary.get("counts")
            present_count = sum(statuses.values())
            if not isinstance(counts, dict) or any(type(v) is not int or v < 0 for v in counts.values()):
                raise ReceiveError(f"shard {n}: malformed summary counts")
            if schema == "worker-v1":
                expected_complete = (present_count == len(ids) and all(statuses.get(key, 0) == 0
                    for key in ("INVALID", "UNSTABLE", "TIMEOUT", "ERROR")))
                if (summary.get("completed") != present_count or sum(counts.values()) != present_count
                        or type(summary.get("budget_exhausted")) is not bool
                        or summary.get("complete") is not expected_complete
                        or any(counts.get(key, 0) != statuses.get(key, 0) for key in POINT_STATUSES)):
                    raise ReceiveError(f"shard {n}: worker summary counts/completion differ from available point receipts")
            else:
                expected_complete = (present_count == len(ids) and all(statuses.get(key, 0) == 0
                    for key in ("INVALID", "UNSTABLE", "TIMEOUT", "ERROR")))
                if (present_count != len(ids) or sum(counts.values()) != present_count
                        or summary.get("complete") is not expected_complete
                        or any(counts.get(key, 0) != statuses.get(key, 0) for key in POINT_STATUSES)):
                    raise ReceiveError(f"shard {n}: legacy summary completeness/counts differ from point receipts")
            report["shards"][str(n)] = {"status": "verified", "completed": sum(statuses[s] for s in RESOLVED),
                                         "pending": sum(statuses[s] for s in statuses if s not in RESOLVED),
                                         "counts": dict(sorted(statuses.items()))}
        except (ReceiveError, OSError, TypeError, KeyError, AttributeError) as exc:
            report["errors"].append(str(exc))
            # Any shard-level control/receipt/summary failure invalidates every ID in that shard.
            completed = [raw for raw in completed if raw not in ids]
            pending.extend(raw for raw in ids if raw not in pending)
            report["shards"][str(n)] = {"status": "invalid", "completed": 0, "pending": len(ids)}
    # Stable order follows the info manifest; each ID appears exactly once.
    done_set, pending_set = set(completed), set(pending)
    completed = [raw for ids in shards for raw in ids if raw in done_set and raw not in pending_set]
    pending = [raw for ids in shards for raw in ids if raw in pending_set or raw not in done_set]
    report["status"] = "complete" if not pending and not report["errors"] else "partial"
    report["completed_count"] = len(completed)
    report["pending_count"] = len(pending)
    atomic_json(directory / "completed.json", completed)
    atomic_json(directory / "pending.json", pending)
    atomic_json(directory / "report.json", report)
    report["exit_code"] = 0 if not pending and not report["errors"] else 3
    return report


@contextlib.contextmanager
def receive_lock(directory: Path):
    """Serialize downloads, verification and report replacement across processes."""
    directory.mkdir(parents=True, exist_ok=True)
    lock_path = directory / ".mutation-receive.lock"
    with lock_path.open("a+b") as stream:
        if os.name == "nt":
            import msvcrt
            stream.seek(0)
            if stream.read(1) == b"":
                stream.write(b"0")
                stream.flush()
            stream.seek(0)
            msvcrt.locking(stream.fileno(), msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                stream.seek(0)
                msvcrt.locking(stream.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream.fileno(), fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(stream.fileno(), fcntl.LOCK_UN)


def verify_local_receipts(directory: Path, repo: Path | None = None) -> dict[str, Any]:
    """Validate already downloaded shards and atomically write completed/pending/report.

    Missing shards and unresolved point statuses remain pending. Safe to call from a
    budget fallback; concurrent callers serialize on a directory-local lock.
    """
    directory = directory.resolve()
    repo = (repo or Path(__file__).resolve().parents[1]).resolve()
    with receive_lock(directory):
        return _verify_local_receipts(directory, repo)


def run(directory: Path, gh: str, offline: bool) -> int:
    directory = directory.resolve()
    with receive_lock(directory):
        info, run_id, shards = read_inputs(directory)
        download_error = None
        if not offline:
            try:
                download(gh, run_id, info["sha"], shards, directory / "artifacts")
            except ReceiveError as exc:
                download_error = str(exc)
        report = _verify_local_receipts(directory, Path(__file__).resolve().parents[1])
        if download_error:
            report["errors"].append("download: " + download_error)
            report["status"] = "partial"
            report["exit_code"] = 3
            atomic_json(directory / "report.json", {key: value for key, value in report.items() if key != "exit_code"})
        return int(report["exit_code"])


def default_gh() -> str:
    return "gh" if os.name != "nt" else "gh.exe"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dir", type=Path, required=True, help="directory containing info.json and id")
    parser.add_argument("--gh", default=default_gh(), help="GitHub CLI executable")
    parser.add_argument("--offline", action="store_true", help="verify already-downloaded artifact directories")
    args = parser.parse_args(argv)
    try:
        return run(args.dir, args.gh, args.offline)
    except (ReceiveError, OSError, TypeError, KeyError, AttributeError) as exc:
        print(f"mutation receive error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
