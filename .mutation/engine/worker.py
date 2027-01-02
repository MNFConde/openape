#!/usr/bin/env python3
"""Resumable exact-site worker for openape-desktop-source."""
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

PACKAGE = "openape-desktop-source"
EXPECTED_BASELINE_COUNT = 385
WORKER_BIN = "openape-script-worker"
CLI_BIN = "openape"
TARGET_RE = re.compile(r"^ +(?:Running (?:unittests )?(.+?) \(.+\)|Doc-tests (\S+))\s*$", re.M)
SUMMARY_RE = re.compile(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", re.M)
LIST_RE = re.compile(r"^(successes|failures):\n((?:    [^\n]+\n)+)", re.M)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def safe_errors(text: str, cwd: Path, env: dict) -> list[str]:
    workspace = cwd.parents[1] if len(cwd.parents) > 1 else cwd
    target = env.get("CARGO_TARGET_DIR", "")
    rows = []
    for line in text.splitlines():
        if re.match(r"^error(?:\[[A-Z0-9]+\])?:", line.strip()):
            line = line.strip()
            line = line.replace(str(workspace), "<workspace>")
            if target:
                line = line.replace(target, "<target>")
            rows.append(line[:240])
    return rows[-8:]


def atomic_json(path: Path, obj: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(path.name + ".partial")
    with temp.open("w", encoding="utf-8", newline="\n") as stream:
        json.dump(obj, stream, sort_keys=True, ensure_ascii=False)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temp, path)


def harness(text: str) -> dict:
    targets = list(TARGET_RE.finditer(text))
    counts = [0, 0, 0]
    passed: list[str] = []
    failed: list[str] = []
    ignored: list[str] = []
    details = []
    for index, match in enumerate(targets):
        target = match[1] or "doc/" + match[2]
        end = targets[index + 1].start() if index + 1 < len(targets) else len(text)
        block = text[match.end():end]
        summaries = list(SUMMARY_RE.finditer(block))
        if not summaries:
            raise ValueError("incomplete test target")
        summary = summaries[-1]
        nums = list(map(int, summary.groups()))
        counts = [left + right for left, right in zip(counts, nums)]
        sections = dict(LIST_RE.findall(block[:summary.start()]))
        target_names = {"passed": [], "failed": [], "ignored": []}
        for label, size, dest in (("successes", nums[0], passed), ("failures", nums[1], failed)):
            if size == 0:
                continue
            names = [line.strip() for line in sections.get(label, "").splitlines()]
            if len(names) != size or len(set(names)) != size:
                raise ValueError("test list does not match summary")
            qualified = [target + "::" + name for name in names]
            dest.extend(qualified)
            target_names["passed" if label == "successes" else "failed"] = qualified
        details.append({"target": target, "counts": nums, **target_names})
    if not targets:
        raise ValueError("no Cargo test targets found")
    all_names = passed + failed
    if len(all_names) != len(set(all_names)):
        raise ValueError("duplicate qualified test name")
    return {"counts": counts, "passed": sorted(passed), "failed": sorted(failed),
            "ignored": sorted(ignored), "targets": details}


def parse_key(raw: str, source: Path) -> dict:
    value = json.loads(raw)
    if not isinstance(value, list) or len(value) != 7:
        raise ValueError("key must be an original seven-field mutation id")
    file, _module, _function, start, end, old, new = value
    rel = Path(file) if isinstance(file, str) else Path("/")
    if (rel.is_absolute() or ".." in rel.parts or not file.startswith("crates/desktop-source/")
            or not file.endswith(".rs")):
        raise ValueError("key is outside crates/desktop-source")
    if (type(start) is not int or type(end) is not int or start < 0 or end <= start
            or not isinstance(old, str) or not isinstance(new, str) or old == new):
        raise ValueError("invalid mutation edit")
    path = source / rel
    if path.is_symlink() or not path.is_file():
        raise ValueError("mutation source file missing or linked")
    blob = path.read_bytes()
    old_bytes, new_bytes = old.encode("utf-8"), new.encode("utf-8")
    if end > len(blob) or blob[start:end] != old_bytes:
        raise ValueError("mutation bytes differ from source")
    return {"id": raw, "file": file, "start": start, "end": end,
            "old": old_bytes, "new": new_bytes,
            "source_line": blob[:start].count(b"\n") + 1,
            "input_sha256": sha(blob),
            "mutated_sha256": sha(blob[:start] + new_bytes + blob[end:])}


def input_digest(root: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted((root / "crates/desktop-source").rglob("*.rs")):
        rel = path.relative_to(root).as_posix().encode()
        digest.update(len(rel).to_bytes(4, "big") + rel + path.read_bytes())
    return digest.hexdigest()


def invalid_at_mutation(text: str, mutation: dict | None) -> bool:
    if mutation is None:
        return False
    wanted = mutation["file"].removeprefix("crates/desktop-source/")
    line_wanted = str(mutation["source_line"])
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if not re.match(r"^error(?:\[[A-Z0-9]+\])?:", line.strip()):
            continue
        end = index + 1
        while end < len(lines) and not re.match(r"^error(?:\[[A-Z0-9]+\])?:", lines[end].strip()):
            end += 1
        for match in re.finditer(r"-->\s+(.+?):(\d+):\d+", "\n".join(lines[index:end])):
            file, line_number = match.groups()
            if line_number == line_wanted and (file == wanted or file.endswith("/" + wanted)
                                                or file == mutation["file"]):
                return True
    return False


def run_command(args: list[str], cwd: Path, env: dict, timeout: int,
                mutation: dict | None = None) -> dict:
    started = time.monotonic()
    proc = subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=True)
    try:
        raw, _ = proc.communicate(timeout=timeout)
        code, timed_out = proc.returncode, False
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            raw, _ = proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raw, _ = proc.communicate()
        code = 124
    text = raw.decode("utf-8", errors="replace")
    errors = safe_errors(text, cwd, env)
    compiler_codes = sorted(set(re.findall(r"error\[(E\d+)\]", text)))
    try:
        tests = harness(text)
        parse_error = None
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
    return {"status": status, "code": code, "tests": tests,
            "compiler_codes": compiler_codes, "errors": errors,
            "parse_error": parse_error, "invalid_at_mutation": invalid,
            "seconds": round(time.monotonic() - started, 3)}


def env_for(target: Path) -> dict:
    env = os.environ.copy()
    env.update(CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE="true",
               CARGO_INCREMENTAL="0", CARGO_BUILD_JOBS="3",
               CARGO_TERM_COLOR="never", RUSTFLAGS="",
               CARGO_ENCODED_RUSTFLAGS="")
    return env


def run_suite(root: Path, target: Path, env: dict, baseline: bool,
              mutation: dict | None = None) -> dict:
    crate = root / "crates/desktop-source"
    commands = [
        ["cargo", "test", "--locked", "-p", PACKAGE, "--", "--test-threads=2", "--format", "pretty", "--show-output"],
        ["cargo", "test", "--locked", "-p", PACKAGE, "--examples", "--", "--test-threads=2", "--format", "pretty", "--show-output"],
    ]
    attempts = []
    for cmd in commands:
        attempt = run_command(cmd, crate, env, 600 if baseline else 180, mutation)
        attempts.append(attempt)
        if attempt["code"] != 0:
            break
    statuses = [item["status"] for item in attempts]
    if any(item["tests"] is None for item in attempts):
        merged = None
    else:
        all_targets = [target for item in attempts for target in item["tests"]["targets"]]
        names = [name for item in attempts for name in item["tests"]["passed"]]
        failed = [name for item in attempts for name in item["tests"]["failed"]]
        counts = [sum(item["tests"]["counts"][i] for item in attempts) for i in range(3)]
        merged = {"counts": counts,
                  "passed": sorted(names), "failed": sorted(failed),
                  "ignored": [], "targets": all_targets}
    if "TIMEOUT" in statuses:
        status = "TIMEOUT"
    elif "ERROR" in statuses:
        status = "ERROR"
    elif "INVALID" in statuses:
        status = "INVALID"
    elif "KILLED" in statuses:
        status = "KILLED"
    elif merged is not None and merged["counts"][0] + merged["counts"][1] > 0:
        status = "KILLED" if merged["counts"][1] else "SURVIVED"
    else:
        status = "ERROR"
    return {"status": status, "tests": merged, "commands": attempts}


def build_helpers(root: Path, target: Path, env: dict) -> dict:
    command = ["cargo", "build", "--locked", "--message-format=json-render-diagnostics",
               "-p", "openape-script", "--bin", WORKER_BIN,
               "-p", "openape-cli", "--bin", CLI_BIN]
    proc = subprocess.Popen(command, cwd=root / "crates/desktop-source", env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            start_new_session=True)
    try:
        raw, _ = proc.communicate(timeout=600)
    except subprocess.TimeoutExpired as exc:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.communicate()
        raise RuntimeError("helper binary build timed out") from exc
    if proc.returncode:
        text = raw.decode("utf-8", errors="replace")
        rows = safe_errors(text, root / "crates/desktop-source", env)
        raise RuntimeError("helper binary build failed: " + " | ".join(rows))
    binaries = {}
    for line in raw.decode("utf-8", errors="replace").splitlines():
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("reason") == "compiler-artifact" and row.get("executable"):
            binaries[row.get("target", {}).get("name")] = row["executable"]
    if WORKER_BIN not in binaries or CLI_BIN not in binaries:
        raise RuntimeError("helper artifact path missing")
    env["OPENAPE_TEST_SCRIPT_WORKER"] = binaries[WORKER_BIN]
    env["OPENAPE_TEST_CLI"] = binaries[CLI_BIN]
    return env


def classify_point(root: Path, target: Path, env: dict, key: dict, baseline: dict) -> dict:
    path = root / key["file"]
    original = path.read_bytes()
    if sha(original) != key["input_sha256"] or original[key["start"]:key["end"]] != key["old"]:
        raise ValueError("input changed before point execution")
    attempts = []
    try:
        mutant = original[:key["start"]] + key["new"] + original[key["end"]:]
        path.write_bytes(mutant)
        if sha(path.read_bytes()) != key["mutated_sha256"]:
            raise ValueError("written mutant SHA mismatch")
        attempts.append(run_suite(root, target, env, False, key))
        first = attempts[0]
        if first["status"] == "KILLED":
            if not first["commands"] or first["commands"][-1]["code"] != 101:
                status = "ERROR"
            elif (first["tests"] is None or first["tests"]["counts"][2] != 0 or not first["tests"]["failed"]
                  or not set(first["tests"]["failed"]).issubset(set(baseline["passed"]))):
                status = "UNSTABLE"
            else:
                attempts.append(run_suite(root, target, env, False, key))
                second = attempts[1]
                status = ("KILLED" if second["status"] == "KILLED" and second["tests"] is not None
                          and second["commands"] and second["commands"][-1]["code"] == 101
                          and second["tests"]["counts"][2] == 0
                          and second["tests"]["failed"] == first["tests"]["failed"]
                          and set(second["tests"]["failed"]).issubset(set(baseline["passed"]))
                          else "UNSTABLE")
        elif first["status"] == "SURVIVED":
            tests = first["tests"]
            status = ("SURVIVED" if tests is not None and tests["counts"] == baseline["counts"]
                      and tests["passed"] == baseline["passed"] and tests["counts"][2] == 0
                      else "UNSTABLE")
        else:
            status = first["status"]
    finally:
        path.write_bytes(original)
    if sha(path.read_bytes()) != key["input_sha256"]:
        raise ValueError("source restoration failed")
    if sha(path.read_bytes()) != key["input_sha256"]:
        raise ValueError("restored source SHA mismatch")
    failures = sorted({name for a in attempts if a.get("tests") for name in a["tests"]["failed"]})
    errors = [line for a in attempts for command in a["commands"] for line in command["errors"]]
    codes = sorted({code for a in attempts for command in a["commands"]
                    for code in command.get("compiler_codes", [])})
    return {"id": key["id"], "status": status, "source_sha256": key["input_sha256"],
            "mutant_sha256": key["mutated_sha256"], "attempts": attempts,
            "failed": failures, "compiler_codes": codes,
            "error_summary": errors[-8:]}


def load_baseline(path: Path) -> list[str]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, list) or not all(isinstance(x, str) for x in data):
        raise ValueError("baseline must be a JSON array of passed test-name strings")
    if len(data) != EXPECTED_BASELINE_COUNT or len(data) != len(set(data)) or any("::" not in x for x in data):
        raise ValueError("baseline must contain 385 unique target::test_name strings")
    return sorted(data)


def execute(source: Path, keys_path: Path, output: Path, baseline_path: Path) -> int:
    source = source.resolve(strict=True)
    if not source.is_dir() or not (source / "Cargo.toml").is_file():
        raise ValueError("source must be a Rust workspace root")
    output = output.resolve()
    if output == source or output.is_relative_to(source) or source.is_relative_to(output):
        raise ValueError("source and output must be disjoint")
    output.mkdir(parents=True, exist_ok=True)
    if (output / "workspace").exists() or (output / "target").exists():
        raise ValueError("output must not contain a workspace or target directory")
    raw_keys = json.loads(keys_path.read_text(encoding="utf-8"))
    if not isinstance(raw_keys, list) or not all(isinstance(x, str) for x in raw_keys):
        raise ValueError("keys must be a JSON array of raw mutation id strings")
    if len(raw_keys) != len(set(raw_keys)):
        raise ValueError("duplicate keys are not allowed")
    baseline_names = load_baseline(baseline_path)
    parsed = [parse_key(item, source) for item in raw_keys]
    source_before = input_digest(source)
    point_dir = output / "points"
    point_dir.mkdir(exist_ok=True)
    env = env_for(Path(os.environ.get("CARGO_TARGET_DIR", "/tmp/openape-p10-target")))

    # Temporary source copy is outside --output; target and runner records stay
    # where the caller placed them. Test execution is scoped to one crate.
    scratch_parent = Path(os.environ.get("RUNNER_TEMP", tempfile.gettempdir()))
    scratch_parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="p10-desktop-source-", dir=scratch_parent) as scratch:
        work = Path(scratch) / "source"
        shutil.copytree(source, work, symlinks=False,
                        ignore=shutil.ignore_patterns(".git", "target", "tmp", ".mutation", "__pycache__"))
        try:
            env = build_helpers(work, Path(env["CARGO_TARGET_DIR"]), env)
        except RuntimeError as exc:
            failure = {"status": "ERROR", "phase": "helper-build", "message": str(exc)}
            atomic_json(output / "rejected-control.json", failure)
            print("Cargo helper build failed: " + str(exc), file=sys.stderr)
            raise
        baseline = run_suite(work, Path(env["CARGO_TARGET_DIR"]), env, True)
        if baseline["status"] != "SURVIVED" or baseline["tests"] is None:
            atomic_json(output / "rejected-control.json", baseline)
            details = [error for attempt in baseline["commands"] for error in attempt["errors"]]
            print("Cargo baseline failed: " + " | ".join(details), file=sys.stderr)
            raise RuntimeError("baseline control did not complete successfully")
        if baseline["tests"]["counts"][2] != 0:
            atomic_json(output / "rejected-control.json", baseline)
            raise RuntimeError("baseline contains ignored tests")
        if baseline["tests"]["passed"] != baseline_names:
            mismatch = {"status": "ERROR", "phase": "baseline-compare",
                        "missing": sorted(set(baseline_names) - set(baseline["tests"]["passed"])),
                        "unexpected": sorted(set(baseline["tests"]["passed"]) - set(baseline_names)),
                        "actual_counts": baseline["tests"]["counts"]}
            atomic_json(output / "rejected-control.json", mismatch)
            raise RuntimeError("baseline passed list differs from supplied control")
        control = {"status": "SURVIVED", "counts": baseline["tests"]["counts"],
                   "passed": baseline["tests"]["passed"], "ignored": [],
                   "target_count": len(baseline["tests"]["targets"])}
        atomic_json(output / "control.json", control)
        for index, key in enumerate(parsed):
            point_file = point_dir / (sha(key["id"].encode()) + ".json")
            if point_file.exists():
                existing = json.loads(point_file.read_text(encoding="utf-8"))
                if existing.get("id") == key["id"] and existing.get("source_sha256") == key["input_sha256"]:
                    continue
                raise ValueError("existing point checkpoint conflicts with input")
            result = classify_point(work, Path(env["CARGO_TARGET_DIR"]), env, key, baseline["tests"])
            atomic_json(point_file, result)
            atomic_json(output / "progress.json", {"completed": index + 1, "requested": len(parsed),
                                                    "last_status": result["status"]})
    if input_digest(source) != source_before:
        raise RuntimeError("input source changed during worker execution")
    results = [json.loads((point_dir / (sha(key["id"].encode()) + ".json")).read_text(encoding="utf-8"))
               for key in parsed]
    counts = {status: sum(row["status"] == status for row in results)
              for status in ("KILLED", "SURVIVED", "INVALID", "UNSTABLE", "TIMEOUT", "ERROR")}
    summary = {"schema": "openape-desktop-source-worker-v2", "package": PACKAGE,
               "source_sha256": source_before, "baseline_count": len(baseline_names),
               "requested": len(parsed), "counts": counts,
               "complete": len(results) == len(parsed) and not any(counts[s] for s in ("INVALID", "UNSTABLE", "TIMEOUT", "ERROR"))}
    atomic_json(output / "summary.json", summary)
    print(json.dumps({"complete": summary["complete"], "requested": len(parsed), "counts": counts}, sort_keys=True))
    return 0 if summary["complete"] else 4


def main() -> int:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--keys", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        return execute(args.source, args.keys, args.output, args.baseline)
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as exc:
        print("worker error: " + str(exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
