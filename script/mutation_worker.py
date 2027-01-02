#!/usr/bin/env python3
"""Run exact-site Rust mutations with validated, resumable point receipts."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

_TOOL_DIR = Path(__file__).resolve().parent
if str(_TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(_TOOL_DIR))
try:
    from . import mutation_receive as RECEIVE
except ImportError:
    import mutation_receive as RECEIVE

SCHEMA = "openape-mutation-worker-v1"
BASELINE_SCHEMA = "openape-mutation-baseline-v1"
WORKER_PACKAGE = "openape-script"
WORKER_BIN = "openape-script-worker"
CLI_PACKAGE = "openape-cli"
CLI_BIN = "openape"
TARGET_RE = re.compile(r"^ +(?:Running (?:unittests )?(.+?) \(.+\)|Doc-tests (\S+))\s*$", re.M)
SUMMARY_RE = re.compile(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", re.M)
LIST_RE = re.compile(r"^(successes|failures):\n((?:    [^\n]+\n)+)", re.M)
SKIP_DIRS = {".git", "target", "tmp", ".mutation", "__pycache__", ".pytest_cache", ".mypy_cache"}
EXIT_BUDGET = 75


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical_json(value: Any) -> bytes:
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":")) + "\n").encode()


def atomic_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, name = tempfile.mkstemp(prefix=path.name + ".", suffix=".partial", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(canonical_json(value))
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(name, path)
        try:
            dir_fd = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(dir_fd)
            finally:
                os.close(dir_fd)
        except OSError:
            pass
    finally:
        try:
            os.unlink(name)
        except FileNotFoundError:
            pass


def harness(text: str) -> dict[str, Any]:
    targets = list(TARGET_RE.finditer(text))
    counts = [0, 0, 0]
    passed: list[str] = []
    failed: list[str] = []
    details = []
    for index, match in enumerate(targets):
        target = match[1] or "doc/" + match[2]
        end = targets[index + 1].start() if index + 1 < len(targets) else len(text)
        block = text[match.end():end]
        summaries = list(SUMMARY_RE.finditer(block))
        if not summaries:
            raise ValueError("incomplete Cargo test target")
        nums = list(map(int, summaries[-1].groups()))
        counts = [a + b for a, b in zip(counts, nums)]
        sections = dict(LIST_RE.findall(block[:summaries[-1].start()]))
        row: dict[str, Any] = {"target": target, "counts": nums, "passed": [], "failed": []}
        for label, count, sink, key in (("successes", nums[0], passed, "passed"),
                                        ("failures", nums[1], failed, "failed")):
            if count:
                names = [line.strip() for line in sections.get(label, "").splitlines()]
                if len(names) != count or len(set(names)) != count:
                    raise ValueError("Cargo test list does not match summary")
                qualified = [target + "::" + item for item in names]
                sink.extend(qualified)
                row[key] = qualified
        details.append(row)
    if not targets:
        raise ValueError("no Cargo test targets found")
    if len(passed + failed) != len(set(passed + failed)):
        raise ValueError("duplicate qualified test name")
    return {"counts": counts, "passed": sorted(passed), "failed": sorted(failed),
            "ignored": [], "targets": details}


def load_baseline(path: Path, package: str) -> list[str]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(data, list):
        names = data
    elif isinstance(data, dict):
        allowed = {"schema", "package", "names", "count", "names_sha256"}
        if set(data) != allowed or data.get("schema") != BASELINE_SCHEMA:
            raise ValueError("baseline metadata schema or fields are invalid")
        if data.get("package") != package:
            raise ValueError("baseline package metadata differs from --package")
        names = data.get("names")
        if not isinstance(names, list):
            raise ValueError("baseline names metadata is invalid")
        if type(data.get("count")) is not int or data["count"] != len(names):
            raise ValueError("baseline count metadata is invalid")
        if data.get("names_sha256") != sha(canonical_json(sorted(names))):
            raise ValueError("baseline names digest is invalid")
    else:
        raise ValueError("baseline must be a complete JSON name array or metadata object")
    if (not isinstance(names, list) or not names or not all(isinstance(item, str) for item in names)
            or len(names) != len(set(names)) or any("::" not in item for item in names)):
        raise ValueError("baseline must contain unique target::test_name strings")
    return sorted(names)


def package_metadata(source: Path, package: str) -> dict[str, Any]:
    try:
        raw = subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=source,
            stderr=subprocess.STDOUT, text=True)
    except (OSError, subprocess.CalledProcessError) as exc:
        raise RuntimeError("cargo metadata failed") from exc
    meta = json.loads(raw)
    found = [p for p in meta.get("packages", []) if p.get("name") == package]
    if len(found) != 1:
        raise ValueError("--package must identify exactly one workspace package")
    manifest = Path(found[0]["manifest_path"]).resolve()
    root = Path(meta["workspace_root"]).resolve()
    if not manifest.is_relative_to(root):
        raise ValueError("selected package is outside the workspace")
    example_targets = []
    for target in found[0].get("targets", []):
        if "example" not in target.get("kind", []):
            continue
        source_path = Path(target["src_path"]).resolve()
        if not source_path.is_relative_to(manifest.parent):
            raise ValueError("example target is outside the selected package")
        example_targets.append(source_path.relative_to(manifest.parent).as_posix())
    return {"manifest": manifest.relative_to(root).as_posix(),
            "package_root": manifest.parent.relative_to(root).as_posix(),
            "workspace_root": str(root), "example_targets": sorted(example_targets)}


def source_files(source: Path) -> list[Path]:
    try:
        raw = subprocess.check_output(["git", "ls-files", "-z", "--cached"], cwd=source)
    except (OSError, subprocess.CalledProcessError) as exc:
        raise ValueError("source must be a Git workspace so untracked files can be excluded") from exc
    paths = []
    for value in raw.decode("utf-8", errors="strict").split("\0"):
        if not value:
            continue
        rel = Path(value)
        if any(part in SKIP_DIRS for part in rel.parts):
            continue
        path = source / rel
        if path.is_file() and not path.is_symlink():
            paths.append(rel)
    return sorted(paths, key=lambda item: item.as_posix())


def tree_digest(source: Path, paths: list[Path]) -> str:
    digest = hashlib.sha256()
    for rel in paths:
        name = rel.as_posix().encode()
        blob = (source / rel).read_bytes()
        digest.update(len(name).to_bytes(4, "big") + name + len(blob).to_bytes(8, "big") + blob)
    return digest.hexdigest()


def copy_tracked_source(source: Path, dest: Path, paths: list[Path]) -> None:
    dest.mkdir(parents=True)
    for rel in paths:
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / rel, target)


def parse_key(raw: str, source: Path, package_root: str) -> dict[str, Any]:
    value = json.loads(raw)
    if not isinstance(value, list) or len(value) != 7:
        raise ValueError("key must be an original seven-field mutation id")
    file, _module, _function, start, end, old, new = value
    rel = Path(file) if isinstance(file, str) else Path("/")
    allowed = Path(package_root)
    if (rel.is_absolute() or ".." in rel.parts or not file.endswith(".rs")
            or not rel.is_relative_to(allowed)):
        raise ValueError("key is outside the selected Cargo package")
    if (type(start) is not int or type(end) is not int or start < 0 or end <= start
            or not isinstance(old, str) or not isinstance(new, str) or old == new):
        raise ValueError("invalid mutation edit")
    path = source / rel
    if path.is_symlink() or not path.is_file():
        raise ValueError("mutation source file missing or linked")
    blob = path.read_bytes()
    old_bytes, new_bytes = old.encode(), new.encode()
    if end > len(blob) or blob[start:end] != old_bytes:
        raise ValueError("mutation bytes differ from source")
    return {"id": raw, "file": file, "start": start, "end": end, "old": old_bytes,
            "new": new_bytes, "source_line": blob[:start].count(b"\n") + 1,
            "package_file": rel.relative_to(allowed).as_posix(),
            "input_sha256": sha(blob), "mutated_sha256": sha(blob[:start] + new_bytes + blob[end:])}


def safe_errors(text: str, source: Path, env: dict[str, str]) -> list[str]:
    rows = []
    for line in text.splitlines():
        if re.match(r"^error(?:\[[A-Z0-9]+\])?:", line.strip()):
            line = line.strip().replace(str(source), "<workspace>")
            target = env.get("CARGO_TARGET_DIR", "")
            if target:
                line = line.replace(target, "<target>")
            rows.append(line[:240])
    return rows[-8:]


def invalid_at_mutation(text: str, mutation: dict[str, Any] | None) -> bool:
    if mutation is None:
        return False
    rel = mutation["file"]
    package_file = mutation.get("package_file", rel)
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if not re.match(r"^error(?:\[[A-Z0-9]+\])?:", line.strip()):
            continue
        end = index + 1
        while end < len(lines) and not re.match(r"^error(?:\[[A-Z0-9]+\])?:", lines[end].strip()):
            end += 1
        for file, line_no in re.findall(r"-->\s+(.+?):(\d+):\d+", "\n".join(lines[index:end])):
            if (int(line_no) == mutation["source_line"]
                    and (file == rel or file.endswith("/" + rel) or file == package_file
                         or file.endswith("/" + package_file))):
                return True
    return False


def run_command(command: list[str], cwd: Path, env: dict[str, str], timeout: float,
                source: Path, mutation: dict[str, Any] | None = None) -> dict[str, Any]:
    started = time.monotonic()
    kwargs = {}
    if os.name == "nt":
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    proc = subprocess.Popen(command, cwd=cwd, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=(os.name != "nt"), **kwargs)
    try:
        raw, _ = proc.communicate(timeout=max(0.001, timeout))
        code, timed_out = proc.returncode, False
    except subprocess.TimeoutExpired:
        timed_out = True
        raw = terminate_process_group(proc)
        code = 124
    text = raw.decode("utf-8", errors="replace")
    try:
        tests, parse_error = harness(text), None
    except ValueError as exc:
        tests, parse_error = None, str(exc)
    invalid = invalid_at_mutation(text, mutation)
    if timed_out:
        status = "TIMEOUT"
    elif code == 0 and tests and tests["counts"][1] == 0:
        status = "SURVIVED"
    elif code == 101 and tests and tests["counts"][1] > 0:
        status = "KILLED"
    elif invalid:
        status = "INVALID"
    else:
        status = "ERROR"
    return {"status": status, "code": code, "tests": tests, "parse_error": parse_error,
            "invalid_at_mutation": invalid,
            "compiler_codes": sorted(set(re.findall(r"error\[(E\d+)\]", text))),
            "errors": safe_errors(text, source, env),
            "seconds": round(time.monotonic() - started, 3)}


def env_for(target: Path) -> dict[str, str]:
    env = os.environ.copy()
    env.update(CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               CARGO_BUILD_JOBS=env.get("OPENAPE_MUTATION_JOBS", "3"),
               CARGO_TERM_COLOR="never", RUSTFLAGS="", CARGO_ENCODED_RUSTFLAGS="")
    return env


def terminate_process_group(proc: subprocess.Popen) -> bytes:
    if os.name == "nt":
        try:
            subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           timeout=5, check=False)
        except (OSError, subprocess.TimeoutExpired):
            proc.kill()
        if proc.poll() is None:
            proc.kill()
        raw, _ = proc.communicate()
        return raw
    else:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    try:
        raw, _ = proc.communicate(timeout=5)
        return raw
    except subprocess.TimeoutExpired:
        if os.name == "nt":
            try:
                subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                               timeout=5, check=False)
            except (OSError, subprocess.TimeoutExpired):
                proc.kill()
        else:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        raw, _ = proc.communicate()
        return raw


def run_suite(root: Path, package: str, package_root: Path, target: Path,
              env: dict[str, str], examples: bool, timeout: float,
              mutation: dict[str, Any] | None = None,
              deadline: float | None = None) -> dict[str, Any]:
    commands = [["cargo", "test", "--locked", "-p", package, "--", "--test-threads=2",
                 "--format", "pretty", "--show-output"]]
    if examples:
        commands.append(["cargo", "test", "--locked", "-p", package, "--examples", "--",
                         "--test-threads=2", "--format", "pretty", "--show-output"])
    attempts = []
    for command in commands:
        command_timeout = timeout
        if deadline is not None:
            command_timeout = min(command_timeout, deadline - time.monotonic())
            if command_timeout <= 0:
                attempts.append({"status": "TIMEOUT", "code": 124, "tests": None,
                                 "parse_error": "budget exhausted before command", "errors": [],
                                 "compiler_codes": [], "invalid_at_mutation": False, "seconds": 0.0})
                break
        attempt = run_command(command, package_root, env, command_timeout, root, mutation)
        attempts.append(attempt)
        if attempt["code"] != 0:
            break
    tests = None
    if all(item["tests"] is not None for item in attempts):
        rows = [item["tests"] for item in attempts]
        tests = {"counts": [sum(row["counts"][i] for row in rows) for i in range(3)],
                 "passed": sorted(name for row in rows for name in row["passed"]),
                 "failed": sorted(name for row in rows for name in row["failed"]),
                 "ignored": sorted(name for row in rows for name in row["ignored"]),
                 "targets": [target for row in rows for target in row["targets"]]}
    statuses = [item["status"] for item in attempts]
    status = ("TIMEOUT" if "TIMEOUT" in statuses else "INVALID" if "INVALID" in statuses
              else "ERROR" if "ERROR" in statuses else "KILLED" if tests and tests["failed"]
              else "SURVIVED" if tests else "ERROR")
    return {"status": status, "tests": tests, "commands": attempts}


def package_uses_examples(baseline_names: list[str]) -> bool:
    return any(name.startswith("examples/") or "::examples/" in name for name in baseline_names)


def validate_example_baseline(baseline_names: list[str], example_targets: list[str]) -> bool:
    wants_examples = package_uses_examples(baseline_names)
    if wants_examples and not example_targets:
        raise ValueError("baseline requests examples but Cargo metadata has no example targets")
    requested = {name.split("::", 1)[0] for name in baseline_names if name.startswith("examples/")}
    missing = requested.difference(example_targets)
    if missing:
        raise ValueError("baseline names example tests absent from Cargo metadata: "
                         + ", ".join(sorted(missing)))
    return wants_examples


def helper_dependencies(meta: dict[str, Any], package: str) -> set[str]:
    packages = {row["name"]: row for row in meta.get("packages", [])}
    pending = [package]
    seen = set()
    while pending:
        name = pending.pop()
        if name in seen or name not in packages:
            continue
        seen.add(name)
        pending.extend(dep.get("name") for dep in packages[name].get("dependencies", [])
                       if dep.get("name") in packages)
    return seen


def build_helpers(root: Path, target: Path, env: dict[str, str], packages: set[str],
                  timeout: float) -> bool:
    selected = []
    for package, binary in ((WORKER_PACKAGE, WORKER_BIN), (CLI_PACKAGE, CLI_BIN)):
        if package in packages:
            selected.extend(["-p", package, "--bin", binary])
    if not selected:
        return True
    command = ["cargo", "build", "--locked", "--message-format=json-render-diagnostics", *selected]
    kwargs = {}
    if os.name == "nt":
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    try:
        proc = subprocess.Popen(command, cwd=root, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, start_new_session=(os.name != "nt"), **kwargs)
    except OSError as exc:
        raise RuntimeError("could not start real workspace helper build") from exc
    try:
        raw, _ = proc.communicate(timeout=max(0.001, timeout))
    except subprocess.TimeoutExpired:
        terminate_process_group(proc)
        return False
    if proc.returncode:
        details = safe_errors(raw.decode("utf-8", errors="replace"), root, env)
        raise RuntimeError("build of real workspace helper binaries failed: " + " | ".join(details))
    artifacts = {}
    for line in raw.decode("utf-8", errors="replace").splitlines():
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("reason") == "compiler-artifact" and row.get("executable"):
            artifacts[row.get("target", {}).get("name")] = row["executable"]
    for name, key in ((WORKER_BIN, "OPENAPE_TEST_SCRIPT_WORKER"), (CLI_BIN, "OPENAPE_TEST_CLI")):
        if name in selected and name not in artifacts:
            raise RuntimeError("Cargo did not report requested helper executable")
        if name in artifacts:
            env[key] = artifacts[name]
    return True


def suite_with_deadline(root: Path, package: str, package_root: Path, target: Path,
                        env: dict[str, str], examples: bool, deadline: float,
                        mutation: dict[str, Any] | None = None) -> dict[str, Any]:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return {"status": "TIMEOUT", "tests": None, "commands": []}
    return run_suite(root, package, package_root, target, env, examples,
                     min(600.0 if mutation is None else 180.0, remaining), mutation, deadline)


def classify_point(root: Path, package: str, package_root: Path, target: Path,
                   env: dict[str, str], examples: bool, key: dict[str, Any],
                   baseline: dict[str, Any], deadline: float) -> dict[str, Any]:
    path = root / key["file"]
    original = path.read_bytes()
    if sha(original) != key["input_sha256"] or original[key["start"]:key["end"]] != key["old"]:
        raise ValueError("input changed before point execution")
    attempts = []
    try:
        path.write_bytes(original[:key["start"]] + key["new"] + original[key["end"]:])
        if sha(path.read_bytes()) != key["mutated_sha256"]:
            raise ValueError("written mutant SHA mismatch")
        attempts.append(suite_with_deadline(root, package, package_root, target, env,
                                            examples, deadline, key))
        first = attempts[0]
        if first["status"] == "KILLED":
            if (first["tests"] is None or first["tests"]["counts"][2] != 0
                    or not first["tests"]["failed"]
                    or not set(first["tests"]["failed"]).issubset(set(baseline["passed"]))):
                status = "UNSTABLE"
            elif time.monotonic() >= deadline:
                status = "TIMEOUT"
            else:
                attempts.append(suite_with_deadline(root, package, package_root, target, env,
                                                    examples, deadline, key))
                second = attempts[1]
                status = ("KILLED" if second["status"] == "KILLED" and second["tests"] is not None
                          and second["tests"]["counts"][2] == 0
                          and second["tests"]["failed"] == first["tests"]["failed"]
                          and set(second["tests"]["failed"]).issubset(set(baseline["passed"]))
                          else "TIMEOUT" if second["status"] == "TIMEOUT" else "UNSTABLE")
        elif first["status"] == "SURVIVED":
            actual = first["tests"]
            status = ("SURVIVED" if actual is not None and actual["counts"] == baseline["counts"]
                      and actual["passed"] == baseline["passed"] and actual["counts"][2] == 0
                      else "UNSTABLE")
        else:
            status = first["status"]
    finally:
        path.write_bytes(original)
    if sha(path.read_bytes()) != key["input_sha256"]:
        raise ValueError("source restoration failed")
    return {"schema": SCHEMA, "id": key["id"], "package": package, "status": status,
            "source_sha256": key["input_sha256"], "mutant_sha256": key["mutated_sha256"],
            "attempts": attempts}


def point_path(output: Path, raw_id: str) -> Path:
    return output / "points" / (sha(raw_id.encode()) + ".json")


def validate_point(path: Path, key: dict[str, Any], package: str, source_digest: str,
                   baseline_names: list[str], source_root: Path) -> dict[str, Any]:
    try:
        row = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError("existing point receipt is unreadable") from exc
    RECEIVE.verify_point(row, key["id"], (source_root / key["file"]).read_bytes(),
                         baseline_names, schema="worker-v1", package=package,
                         source_digest=source_digest)
    return row


def validate_control(row: dict[str, Any], input_meta: dict[str, Any],
                     baseline_names: list[str]) -> None:
    RECEIVE.verify_control(row, baseline_names, 0,
                           source_digest=input_meta["source_digest"], package=input_meta["package"])


def write_summary(output: Path, input_meta: dict[str, Any], parsed: list[dict[str, Any]],
                  source_digest: str, baseline_digest: str, budget_exhausted: bool,
                  baseline_names: list[str] | None, source_root: Path) -> dict[str, Any]:
    point_dir = output / "points"
    expected_names = {sha(key["id"].encode()) + ".json" for key in parsed}
    actual_names = {path.name for path in point_dir.glob("*.json")} if point_dir.is_dir() else set()
    if not actual_names <= expected_names:
        raise ValueError("output contains point receipts outside the requested key set")
    results = []
    for key in parsed:
        path = point_path(output, key["id"])
        if path.exists():
            results.append(validate_point(path, key, input_meta["package"], source_digest,
                                          baseline_names or [], source_root))
    counts = {status: sum(row["status"] == status for row in results)
              for status in ("KILLED", "SURVIVED", "INVALID", "UNSTABLE", "TIMEOUT", "ERROR")}
    summary = {**input_meta, "requested": len(parsed), "completed": len(results),
               "counts": counts, "budget_exhausted": budget_exhausted,
               "complete": len(results) == len(parsed) and not any(
                   counts[s] for s in ("INVALID", "UNSTABLE", "TIMEOUT", "ERROR"))}
    atomic_json(output / "summary.json", summary)
    return summary


def execute(source_arg: Path, keys_path: Path, baseline_path: Path, output_arg: Path,
            package: str, budget_seconds: float, capture_baseline: bool = False) -> int:
    deadline = time.monotonic() + budget_seconds
    source = source_arg.resolve(strict=True)
    if not source.is_dir() or not (source / "Cargo.toml").is_file():
        raise ValueError("source must be a Rust workspace root")
    output = output_arg.resolve()
    if output == source or output.is_relative_to(source) or source.is_relative_to(output):
        raise ValueError("source and output must be disjoint")
    metadata = package_metadata(source, package)
    package_root = source / metadata["package_root"]
    if capture_baseline:
        if baseline_path.exists():
            raise ValueError("--capture-baseline requires a baseline path that does not exist")
        if (output_arg.resolve() / "control.json").exists():
            raise ValueError("--capture-baseline cannot reuse an existing output control")
        baseline_names = None
        examples = bool(metadata["example_targets"])
    else:
        baseline_names = load_baseline(baseline_path, package)
        examples = validate_example_baseline(baseline_names, metadata["example_targets"])
    raw_keys = json.loads(keys_path.read_text(encoding="utf-8"))
    if not isinstance(raw_keys, list) or not all(isinstance(item, str) for item in raw_keys):
        raise ValueError("keys must be a JSON array of raw mutation ID strings")
    if len(raw_keys) != len(set(raw_keys)):
        raise ValueError("duplicate mutation IDs are not allowed")
    paths = source_files(source)
    parsed = [parse_key(raw, source, metadata["package_root"]) for raw in raw_keys]
    tracked_paths = {path.as_posix() for path in paths}
    if any(key["file"] not in tracked_paths for key in parsed):
        raise ValueError("mutation key source file must be Git-tracked")
    source_digest = tree_digest(source, paths)
    baseline_digest = sha(canonical_json(baseline_names))
    input_meta = {"schema": SCHEMA, "package": package, "source_digest": source_digest,
                  "baseline_digest": baseline_digest,
                  "baseline_count": len(baseline_names) if baseline_names is not None else None,
                  "examples": examples}
    output.mkdir(parents=True, exist_ok=True)
    control_path = output / "control.json"
    if control_path.exists():
        try:
            control = json.loads(control_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise ValueError("existing control receipt is unreadable") from exc
        validate_control(control, input_meta, baseline_names)
    target = Path(os.environ.get("CARGO_TARGET_DIR") or output / ".cargo-target").resolve()
    if target.is_relative_to(source):
        raise ValueError("CARGO_TARGET_DIR must not be inside --source")
    env = env_for(target)
    packages = {package}
    try:
        meta = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps",
                                                   "--format-version", "1"], cwd=source))
        packages = helper_dependencies(meta, package)
    except (OSError, subprocess.CalledProcessError, json.JSONDecodeError) as exc:
        raise RuntimeError("could not inspect workspace package metadata") from exc
    point_dir = output / "points"
    point_dir.mkdir(exist_ok=True)
    scratch_parent = Path(os.environ.get("RUNNER_TEMP", output / ".runner-temp"))
    scratch_parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="openape-mutation-source-", dir=scratch_parent) as scratch:
        work = Path(scratch) / "workspace"
        copy_tracked_source(source, work, paths)
        work_package_root = work / metadata["package_root"]
        helper_remaining = deadline - time.monotonic()
        if helper_remaining <= 0:
            summary = write_summary(output, input_meta, parsed, source_digest,
                                    baseline_digest, True, baseline_names, source)
            atomic_json(output / "progress.json", {**input_meta, "completed": summary["completed"],
                "requested": len(parsed), "budget_exhausted": True})
            return EXIT_BUDGET
        try:
            helpers_ready = build_helpers(work, target, env, packages, helper_remaining)
        except RuntimeError as exc:
            atomic_json(output / "rejected-control.json", {**input_meta, "status": "ERROR",
                                                              "phase": "helper-build", "message": str(exc)})
            raise
        if not helpers_ready:
            summary = write_summary(output, input_meta, parsed, source_digest,
                                    baseline_digest, True, baseline_names, source)
            atomic_json(output / "progress.json", {**input_meta, "completed": summary["completed"],
                "requested": len(parsed), "budget_exhausted": True, "phase": "helper-build"})
            return EXIT_BUDGET
        if control_path.exists():
            baseline = {"counts": [len(baseline_names), 0, 0], "passed": baseline_names}
        else:
            control_run = suite_with_deadline(work, package, work_package_root, target, env,
                                              input_meta["examples"], deadline)
            if control_run["status"] != "SURVIVED" or control_run["tests"] is None:
                atomic_json(output / "rejected-control.json", {**input_meta, **control_run})
                if control_run["status"] == "TIMEOUT":
                    write_summary(output, input_meta, parsed, source_digest, baseline_digest,
                                  True, baseline_names, source)
                    atomic_json(output / "progress.json", {**input_meta, "budget_exhausted": True,
                                                              "completed": 0, "requested": len(parsed)})
                    return EXIT_BUDGET
                raise RuntimeError("Cargo baseline control did not complete successfully")
            got = control_run["tests"]
            if got["counts"][1] != 0 or got["counts"][2] != 0 or (capture_baseline and not got["passed"]) or (baseline_names is not None
                                                                     and got["passed"] != baseline_names):
                atomic_json(output / "rejected-control.json", {**input_meta, **control_run,
                    "missing": sorted(set(baseline_names or []) - set(got["passed"])),
                    "unexpected": sorted(set(got["passed"]) - set(baseline_names or []))})
                raise RuntimeError("Cargo control differs from complete supplied baseline")
            baseline = got
            if capture_baseline:
                if baseline_path.exists():
                    raise ValueError("baseline capture destination appeared during worker startup")
                atomic_json(baseline_path, got["passed"])
                baseline_names = got["passed"]
                baseline_digest = sha(canonical_json(baseline_names))
                input_meta["baseline_digest"] = baseline_digest
                input_meta["baseline_count"] = len(baseline_names)
                input_meta["examples"] = package_uses_examples(baseline_names)
            atomic_json(control_path, {**input_meta, "passed": baseline_names,
                                       "counts": got["counts"], "targets": got["targets"]})
        completed = 0
        for key in parsed:
            path = point_path(output, key["id"])
            if path.exists():
                row = validate_point(path, key, package, source_digest, baseline_names, source)
            else:
                if time.monotonic() >= deadline:
                    break
                row = classify_point(work, package, work_package_root, target, env,
                                     input_meta["examples"], key, baseline, deadline)
                row.update(source_digest=source_digest, baseline_digest=baseline_digest)
                atomic_json(path, row)
            completed += 1
            atomic_json(output / "progress.json", {**input_meta, "completed": completed,
                "requested": len(parsed), "last_id": key["id"], "last_status": row["status"]})
    current_paths = source_files(source)
    if tree_digest(source, current_paths) != source_digest:
        raise RuntimeError("input source changed during worker execution")
    summary = write_summary(output, input_meta, parsed, source_digest, baseline_digest,
                            time.monotonic() >= deadline, baseline_names, source)
    counts = summary["counts"]
    exhausted = summary["budget_exhausted"] or summary["completed"] != len(parsed)
    print(json.dumps({"complete": summary["complete"], "completed": summary["completed"],
                      "requested": len(parsed), "counts": counts}, sort_keys=True))
    return EXIT_BUDGET if exhausted or counts["TIMEOUT"] else 0 if summary["complete"] else 4


def main() -> int:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--keys", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--package", required=True)
    parser.add_argument("--budget-seconds", type=float, required=True)
    parser.add_argument("--capture-baseline", action="store_true")
    args = parser.parse_args()
    if not (args.budget_seconds > 0 and args.budget_seconds < float("inf")):
        parser.error("--budget-seconds must be finite and positive")
    try:
        return execute(args.source, args.keys, args.baseline, args.output,
                       args.package, args.budget_seconds, args.capture_baseline)
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as exc:
        print("worker error: " + str(exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
