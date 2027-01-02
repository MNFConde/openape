#!/usr/bin/env python3
"""Route mutation IDs incrementally and plan duration-balanced shards.

Input IDs are their original JSON-array strings (the first array item is a
repository-relative source path), one per line or in a JSON array of strings.
The emitted shard entries preserve those strings byte-for-byte.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tempfile
from typing import Iterable, Mapping, Sequence

DEFAULT_MINUTES = 30
DEFAULT_POINT_SECONDS = 100.0
CHECKPOINT_SCHEMA = 1


def _json_array_id(raw: str) -> tuple[str, ...]:
    try:
        value = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ValueError(f"invalid mutation ID JSON: {raw[:100]}") from exc
    if (not isinstance(value, list) or len(value) != 7
            or not all(isinstance(value[i], str) for i in (0, 1, 2, 5, 6))
            or type(value[3]) is not int or type(value[4]) is not int
            or not 0 <= value[3] < value[4] or value[5] == value[6]):
        raise ValueError("expected a seven-field mutation ID with a valid byte range")
    path = PurePosixPath(value[0])
    if not value[0] or path == PurePosixPath(".") or path.is_absolute() or ".." in path.parts or "\\" in value[0]:
        raise ValueError(f"mutation source path must be repository-relative: {value[0]!r}")
    return tuple(value)


def read_ids(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    if not text.strip():
        return []
    # Accept either JSONL (the pool2 form) or one JSON array containing strings.
    try:
        document = json.loads(text)
    except json.JSONDecodeError:
        rows = [line for line in text.splitlines() if line.strip()]
    else:
        if isinstance(document, list) and all(isinstance(item, str) for item in document):
            rows = document
        else:
            rows = [text.strip()]
    for row in rows:
        _json_array_id(row)
    if len(rows) != len(set(rows)):
        raise ValueError("duplicate mutation IDs in input")
    return rows


def git_changed_paths(repo: Path, base: str, head: str) -> set[str]:
    """Resolve revisions to commits, then return both rename sides from the diff."""
    base_sha = resolve_commit(repo, base)
    head_sha = resolve_commit(repo, head)
    result = subprocess.run(
        ["git", "-C", str(repo), "diff", "--no-renames", "--name-only", "--diff-filter=ACDMRT", "-z", f"{base_sha}...{head_sha}"],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    return {item.decode("utf-8", "surrogateescape") for item in result.stdout.split(b"\0") if item}


def _package_root(path: str) -> str | None:
    parts = PurePosixPath(path).parts
    # A Rust workspace package boundary is the nearest crates/<package> root.
    try:
        index = parts.index("crates")
    except ValueError:
        return None
    if len(parts) > index + 2:
        return "/".join(parts[: index + 2])
    return None


def route_ids(ids: Sequence[str], changed_paths: Iterable[str] | None, *, full: bool = False,
              conservative: bool = True) -> tuple[list[str], dict[str, object]]:
    """Select changed-file mutations; unknown diff scope widens to a full run."""
    parsed = {raw: _json_array_id(raw) for raw in ids}
    if full:
        return list(ids), {"mode": "full", "changed_paths": [], "selected_paths": sorted({v[0] for v in parsed.values()}), "fallback": None}
    if changed_paths is None:
        return list(ids), {"mode": "full-fallback", "changed_paths": [], "selected_paths": sorted({v[0] for v in parsed.values()}), "fallback": "no diff scope supplied"}
    changed = {PurePosixPath(path).as_posix() for path in changed_paths if path}
    if not changed:
        return [], {"mode": "incremental", "changed_paths": [], "selected_paths": [], "fallback": None}

    selected_paths = set(changed)
    fallback = None
    if conservative:
        path_roots = [_package_root(path) for path in changed]
        # A non-source change or an unclassifiable path can affect any package.
        if any(root is None for root in path_roots):
            fallback = "changed path outside a recognized crates/<package> tree"
        else:
            roots = {root for root in path_roots if root is not None}
            selected_paths.update(roots)
    if fallback:
        chosen = list(ids)
        mode = "full-fallback"
    else:
        chosen = []
        for raw, value in parsed.items():
            source = value[0]
            if any(source == p or source.startswith(p.rstrip("/") + "/") for p in selected_paths):
                chosen.append(raw)
        mode = "incremental-conservative" if conservative else "incremental"
        # A diff with no match may be a generated/renamed path or path-root mismatch.
        if not chosen:
            chosen = list(ids)
            mode = "full-fallback"
            fallback = "changed paths matched no mutation source"
    return chosen, {"mode": mode, "changed_paths": sorted(changed), "selected_paths": sorted(selected_paths), "fallback": fallback}


def _load_json(path: Path, default):
    if path is None:
        return default
    value = json.loads(path.read_text(encoding="utf-8"))
    return value


def load_completed(paths: Sequence[Path]) -> set[str]:
    completed: set[str] = set()
    for path in paths:
        value = _load_json(path, [])
        if isinstance(value, dict):
            value = value.get("completed")
        if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
            raise ValueError(f"completed file must contain a JSON array or {{completed: [...]}}: {path}")
        for raw in value:
            _json_array_id(raw)
        completed.update(value)
    return completed


def load_durations(path: Path | None) -> dict[str, float]:
    if path is None:
        return {}
    data = _load_json(path, {})
    if not isinstance(data, dict):
        raise ValueError("duration file must be a JSON object")
    result = {}
    for key, value in data.items():
        if isinstance(value, dict):
            value = value.get("seconds")
        if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value) or value <= 0:
            raise ValueError(f"duration for {key!r} must be a finite positive number")
        result[key] = float(value)
    return result


def _finite_number(value: float, name: str, *, allow_zero: bool = False) -> float:
    if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value):
        raise ValueError(f"{name} must be a finite number")
    invalid = value < 0 if allow_zero else value <= 0
    if invalid:
        qualifier = "non-negative" if allow_zero else "positive"
        raise ValueError(f"{name} must be {qualifier}")
    return float(value)


def ids_fingerprint(ids: Sequence[str]) -> str:
    payload = json.dumps(sorted(ids), ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def load_checkpoint(path: Path, ids: Sequence[str], source_revision: str) -> tuple[set[str], float]:
    data = _load_json(path, None)
    if not isinstance(data, dict) or data.get("schema") != CHECKPOINT_SCHEMA:
        raise ValueError("checkpoint is unbound or has an unsupported schema")
    if not source_revision or data.get("source_revision") != source_revision:
        raise ValueError("checkpoint source revision does not match")
    if data.get("ids_sha256") != ids_fingerprint(ids):
        raise ValueError("checkpoint complete ID set does not match")
    completed = data.get("completed")
    if not isinstance(completed, list) or any(not isinstance(item, str) for item in completed):
        raise ValueError("checkpoint completed IDs must be an array")
    for raw in completed:
        _json_array_id(raw)
    if not set(completed).issubset(ids):
        raise ValueError("checkpoint contains IDs absent from the complete input")
    elapsed = _finite_number(data.get("elapsed_seconds"), "checkpoint elapsed_seconds", allow_zero=True)
    return set(completed), elapsed


def _atomic_write(path: Path, payload: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def write_checkpoint(path: Path, ids: Sequence[str], source_revision: str, completed: set[str],
                     elapsed_seconds: float) -> None:
    if not isinstance(source_revision, str) or not source_revision.strip():
        raise ValueError("checkpoint requires a source revision")
    if not completed.issubset(ids):
        raise ValueError("checkpoint completed IDs must be in the complete input")
    elapsed_seconds = _finite_number(elapsed_seconds, "elapsed_seconds", allow_zero=True)
    payload = json.dumps({
        "schema": CHECKPOINT_SCHEMA,
        "ids_sha256": ids_fingerprint(ids),
        "source_revision": source_revision,
        "elapsed_seconds": elapsed_seconds,
        "completed": sorted(completed),
    }, ensure_ascii=False, indent=2) + "\n"
    _atomic_write(path, payload)


def resolve_commit(repo: Path, revision: str) -> str:
    if not isinstance(revision, str) or not revision:
        raise ValueError("revision must name a commit")
    result = subprocess.run(["git", "-C", str(repo), "rev-parse", "--verify", "--end-of-options",
                             f"{revision}^{{commit}}"],
                            check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    resolved = result.stdout.decode("ascii").strip()
    if not re.fullmatch(r"[0-9a-fA-F]{40}|[0-9a-fA-F]{64}", resolved):
        raise ValueError(f"Git did not resolve {revision!r} to a full commit SHA")
    return resolved.lower()


def git_revision(repo: Path) -> str:
    return resolve_commit(repo, "HEAD")


def working_tree_dirty(repo: Path) -> bool:
    result = subprocess.run(["git", "-C", str(repo), "status", "--porcelain=v1",
                             "--untracked-files=all", "-z"], check=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return bool(result.stdout)


def estimate_seconds(raw: str, durations: Mapping[str, float], fallback_seconds: float) -> float:
    if raw in durations:
        return durations[raw]
    source = _json_array_id(raw)[0]
    return durations.get(source, fallback_seconds)


def balanced_shards(ids: Sequence[str], durations: Mapping[str, float], *, shards: int | None = None,
                    budget_minutes: float = DEFAULT_MINUTES, fallback_seconds: float = DEFAULT_POINT_SECONDS) -> list[list[str]]:
    """LPT scheduling: assign longest estimates first to the currently lightest shard."""
    budget_minutes = _finite_number(budget_minutes, "budget_minutes")
    fallback_seconds = _finite_number(fallback_seconds, "fallback_seconds")
    weights = {raw: _finite_number(estimate_seconds(raw, durations, fallback_seconds), "duration") for raw in ids}
    try:
        total_weight = math.fsum(weights.values())
    except OverflowError as exc:
        raise ValueError("total estimated runtime is not finite") from exc
    if not math.isfinite(total_weight):
        raise ValueError("total estimated runtime is not finite")
    if shards is None:
        shards = min(256, max(1, math.ceil(total_weight / (budget_minutes * 60))))
    if not isinstance(shards, int) or isinstance(shards, bool) or not 1 <= shards <= 256:
        raise ValueError("shard count must be between 1 and 256")
    if not ids:
        return []
    shards = min(shards, len(ids))
    buckets: list[list[str]] = [[] for _ in range(shards)]
    totals = [0.0] * shards
    # Stable tie breaking preserves input order for equal estimates.
    ordered = sorted(enumerate(ids), key=lambda pair: (-weights[pair[1]], pair[0]))
    for _, raw in ordered:
        slot = min(range(shards), key=lambda index: (totals[index], index))
        buckets[slot].append(raw)
        totals[slot] += weights[raw]
    return buckets


def build_plan(ids: Sequence[str], changed_paths: Iterable[str] | None, *, full: bool = False,
               conservative: bool = True, completed: set[str] | None = None,
               durations: Mapping[str, float] | None = None, shards: int | None = None,
               budget_minutes: float = DEFAULT_MINUTES, fallback_seconds: float = DEFAULT_POINT_SECONDS,
               startup_seconds: float = 0.0, elapsed_seconds: float = 0.0) -> dict:
    budget_minutes = _finite_number(budget_minutes, "budget_minutes")
    startup_seconds = _finite_number(startup_seconds, "startup_seconds", allow_zero=True)
    elapsed_seconds = _finite_number(elapsed_seconds, "elapsed_seconds", allow_zero=True)
    routed, route = route_ids(ids, changed_paths, full=full, conservative=conservative)
    completed = completed or set()
    unknown = completed.difference(ids)
    if unknown:
        raise ValueError(f"completed IDs absent from input: {len(unknown)}")
    pending = [raw for raw in routed if raw not in completed]
    durations = durations or {}
    buckets = balanced_shards(pending, durations, shards=shards, budget_minutes=budget_minutes,
                              fallback_seconds=fallback_seconds)
    seconds = {raw: _finite_number(estimate_seconds(raw, durations, fallback_seconds), "duration") for raw in pending}
    try:
        original_estimate = math.fsum(seconds.values())
    except OverflowError as exc:
        raise ValueError("total estimated runtime is not finite") from exc
    if not math.isfinite(original_estimate):
        raise ValueError("total estimated runtime is not finite")
    threshold_seconds = budget_minutes * 60
    executor_reason = "explicit full mode" if full else None
    if executor_reason is None and original_estimate + startup_seconds > threshold_seconds:
        executor_reason = "estimated runtime plus startup exceeds budget"
    if executor_reason is None and elapsed_seconds > threshold_seconds:
        executor_reason = "resumed elapsed runtime exceeds budget"
    executor = "actions" if executor_reason else "local"
    return {
        "route": route,
        "executor": executor,
        "executor_reason": executor_reason,
        "budget_minutes": budget_minutes,
        "startup_seconds": startup_seconds,
        "elapsed_seconds": elapsed_seconds,
        "estimated_seconds": original_estimate,
        "completed_excluded": len(routed) - len(pending),
        "pending": len(pending),
        "shards": [
            {"index": index, "executor": executor,
             "estimated_seconds": sum(seconds[raw] for raw in bucket), "ids": bucket}
            for index, bucket in enumerate(buckets)
        ],
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("ids", type=Path, help="pool2-style raw IDs: JSONL or JSON string array")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument("--base", help="base revision for local git diff (three-dot range)")
    parser.add_argument("--head", help="head commit; with --base, defaults to clean-worktree HEAD")
    parser.add_argument("--full", action="store_true", help="route all input IDs")
    parser.add_argument("--no-conservative", action="store_true", help="route only exact changed source files")
    parser.add_argument("--minutes", type=float, default=DEFAULT_MINUTES, help="target runtime per shard (default 30)")
    parser.add_argument("--shards", type=int, help="explicit shard count; otherwise estimated from --minutes")
    parser.add_argument("--estimate-seconds", type=float, default=DEFAULT_POINT_SECONDS, help="fallback per-ID estimate")
    parser.add_argument("--startup-seconds", type=float, default=0.0, help="estimated executor startup overhead")
    parser.add_argument("--durations", type=Path, help="JSON map from raw ID or source path to seconds")
    parser.add_argument("--completed", type=Path, action="append", default=[], help="completed ID list JSON; repeatable")
    parser.add_argument("--resume", type=Path, help="checkpoint JSON to exclude completed IDs")
    parser.add_argument("--elapsed-seconds", type=float, default=0.0,
                        help="additional elapsed runtime since the checkpoint, used for executor routing")
    parser.add_argument("--source-revision", help="source revision bound into checkpoints; defaults to local HEAD")
    parser.add_argument("--mark-completed", type=Path, help="ID list to add to --resume checkpoint")
    parser.add_argument("--checkpoint", type=Path, help="atomically write merged completed IDs")
    parser.add_argument("--output", type=Path, help="write plan JSON here (default stdout)")
    args = parser.parse_args(argv)
    try:
        if args.base and args.full:
            parser.error("--base cannot be combined with --full")
        if args.head and not (args.base or args.full):
            parser.error("--head requires --base or --full")
        ids = read_ids(args.ids)
        diff_head = resolve_commit(args.repo, args.head) if args.full and args.head else None
        changed = None
        if args.base and not args.full:
            if args.head is None and working_tree_dirty(args.repo):
                raise ValueError("working tree has tracked or untracked changes; clean it or pass an explicit --head commit")
            diff_head = resolve_commit(args.repo, args.head or "HEAD")
            changed = git_changed_paths(args.repo, args.base, diff_head)
        completed = load_completed(args.completed)
        prior_elapsed = 0.0
        needs_source = bool(args.source_revision or args.resume or args.checkpoint)
        actual_source = diff_head or (git_revision(args.repo) if needs_source else None)
        source_revision = resolve_commit(args.repo, args.source_revision) if args.source_revision else actual_source
        if actual_source is not None and source_revision != actual_source:
            raise ValueError("--source-revision must resolve to the actual --head commit")
        if args.resume:
            resumed, prior_elapsed = load_checkpoint(args.resume, ids, source_revision)
            completed.update(resumed)
        marked = set(read_ids(args.mark_completed)) if args.mark_completed else set()
        completed.update(marked)
        plan = build_plan(ids, changed, full=args.full, conservative=not args.no_conservative,
                          completed=completed, durations=load_durations(args.durations), shards=args.shards,
                          budget_minutes=args.minutes, fallback_seconds=args.estimate_seconds,
                          startup_seconds=args.startup_seconds, elapsed_seconds=prior_elapsed + args.elapsed_seconds)
        if args.checkpoint:
            write_checkpoint(args.checkpoint, ids, source_revision, completed,
                             prior_elapsed + args.elapsed_seconds)
        rendered = json.dumps(plan, ensure_ascii=False, indent=2) + "\n"
        if args.output:
            _atomic_write(args.output, rendered)
        else:
            sys.stdout.write(rendered)
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"mutation route failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
