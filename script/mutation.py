"""Run a package mutation plan locally, or send an immutable snapshot to Actions."""
from __future__ import annotations

import argparse
import functools
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

if __package__:
    from . import mutation_receive as receive, mutation_route as route, mutation_worker as worker
else:
    import mutation_receive as receive
    import mutation_route as route
    import mutation_worker as worker

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ".github/workflows/mutation.yml"
REPO = "MNFConde/openape"


def git(*args, data=None, env=None):
    return subprocess.check_output(["git", "-C", str(ROOT), *args], input=data, env=env).decode().strip()


def load(file):
    return json.loads(file.read_bytes())


def covered_ids(path, revision, package):
    """Select a package from a workspace coverage plan without re-encoding point IDs."""
    @functools.cache
    def package_for(folder):
        manifest = receive.git_bytes(ROOT, revision, f"crates/{folder}/Cargo.toml")
        return tomllib.loads(manifest.decode())["package"]["name"]

    found = False
    selected = {}
    with path.open(encoding="utf-8") as stream:
        for number, line in enumerate(stream, 1):
            row = json.loads(line)
            if (not isinstance(row, dict) or not isinstance(row.get("id"), str)
                    or type(row.get("covered")) is not bool):
                raise ValueError(f"malformed coverage record at line {number}")
            raw = row["id"]
            if isinstance(row.get("file"), str) and row["file"].startswith("vendor/"):
                if route._json_array_id(raw)[0] != row["file"]:
                    raise ValueError(f"inconsistent vendor path at line {number}")
                continue
            file = receive.parse_id(raw)["file"]
            if file != row.get("file"):
                raise ValueError(f"inconsistent path at line {number}")
            if package_for(file.split("/")[1]) != package:
                continue
            found = True
            if raw in selected:
                raise ValueError(f"duplicate coverage record at line {number}")
            selected[raw] = row["covered"]
    if not found:
        raise ValueError("package absent from coverage plan")
    return [raw for raw, covered in selected.items() if covered]


def check_ids(ids, revision, package):
    """Check every requested byte replacement before a job can be published."""
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", package):
        raise ValueError("invalid package name")

    @functools.lru_cache(maxsize=64)
    def blob(path):
        return receive.git_bytes(ROOT, revision, path)

    for raw in ids:
        file = receive.parse_id(raw)["file"]
        if not re.fullmatch(r"crates/[A-Za-z0-9_-]+/(?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_.-]+\.rs", file):
            raise ValueError("expected a crates/<name>/...rs source")
        manifest = "/".join(file.split("/")[:2]) + "/Cargo.toml"
        if tomllib.loads(blob(manifest).decode())["package"]["name"] != package:
            raise ValueError(f"point outside selected package: {file}")
        _, _, _, start, end, old, new = json.loads(raw)
        if not 0 <= start < end <= len(blob(file)) or blob(file)[start:end] != old.encode() or old == new:
            raise ValueError(f"stale mutation offset in {file}")


def make_job(directory, source, package, baseline, shards):
    """Build an independent branch without checking out or publishing local history."""
    if not 1 <= len(shards) <= 256 or not all(shards):
        raise ValueError("expected 1–256 nonempty shards")
    ids = [raw for shard in shards for raw in shard]
    if len(ids) != len(set(ids)):
        raise ValueError("duplicate shard assignment")
    check_ids(ids, source, package)
    tree = git("rev-parse", source + "^{tree}")
    if git("ls-tree", source, "--", ".mutation"):
        raise ValueError("reserved path .mutation already exists")
    job = {"package": package, "count": len(shards), "tree": tree}
    files = {WORKFLOW: (ROOT / WORKFLOW).read_bytes(),
             ".mutation/worker.py": (ROOT / "script/mutation_worker.py").read_bytes(),
             ".mutation/mutation_receive.py": (ROOT / "script/mutation_receive.py").read_bytes(),
             ".mutation/job.json": worker.canonical_json(job),
             ".mutation/baseline.json": worker.canonical_json(baseline)}
    for index, shard in enumerate(shards):
        files[f".mutation/shards/{index}.json"] = worker.canonical_json(shard)
    with tempfile.TemporaryDirectory(dir=directory) as scratch:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(scratch).resolve() / "index"))
        git("read-tree", tree, env=env)
        for path, contents in files.items():
            oid = git("hash-object", "-w", "--stdin", data=contents)
            git("update-index", "--add", "--cacheinfo", f"100644,{oid},{path}", env=env)
        job_tree = git("write-tree", env=env)
    parent = git("commit-tree", tree, "-m", f"ci: 固定变异测试源码 {source[:12]}")
    run_sha = git("commit-tree", job_tree, "-p", parent, "-m", "ci: 执行独立变异分片")
    info = dict(job, source=source, sha=run_sha, baseline=baseline, shards=shards,
                branch="p10-mutation-job-" + run_sha[:16])
    worker.atomic_json(directory / "info.json", info)
    return info


def publish(directory, info, gh):
    push_url = git("remote", "get-url", "--push", "origin").removesuffix(".git")
    if push_url not in (f"git@github.com:{REPO}", f"https://github.com/{REPO}",
                        f"ssh://git@github.com/{REPO}"):
        raise ValueError("origin must match the Actions repository")
    sha = info["sha"]
    git("push", "origin", f"{sha}:refs/heads/{info['branch']}")
    for _ in range(24):
        runs = receive.gh_json(gh, f"repos/{REPO}/actions/runs?head_sha={sha}")["workflow_runs"]
        for run in runs:
            if (run["path"] == WORKFLOW and run["head_sha"] == sha
                    and run["head_branch"] == info["branch"] and run["event"] == "push"):
                (directory / "id").write_text(str(run["id"]) + "\n", encoding="ascii")
                print(run["html_url"])
                return
        time.sleep(5)
    raise RuntimeError(f"branch published, workflow id not found for {sha}")


def local_completed(output, ids, revision, package, baseline):
    if not (output / "control.json").is_file():
        if list((output / "points").glob("*.json")):
            raise ValueError("missing local control")
        return set()
    digest = receive.full_tree_digest(ROOT, revision)
    receive.verify_control(load(output / "control.json"), baseline, 0,
                           source_digest=digest, package=package)
    done = set()
    for raw in ids:
        path = worker.point_path(output, raw)
        if path.is_file():
            source = receive.git_bytes(ROOT, revision, json.loads(raw)[0])
            status = receive.verify_point(load(path), raw, source, baseline, schema="worker-v1",
                                          package=package, source_digest=digest)
            if status in receive.RESOLVED:
                done.add(raw)
    return done


def prior_results(paths, revision, package, baseline):
    done = set()
    for directory in paths:
        if not any((directory / name).is_file() for name in ("local.json", "info.json")):
            raise ValueError(f"no execution metadata in {directory}")
        for file in ("local.json", "info.json"):
            if not (directory / file).exists():
                continue
            meta = load(directory / file)
            if (meta["source"], meta["package"], meta["baseline"]) != (revision, package, baseline):
                raise ValueError("cannot reuse results for different source or tests")
            if file == "local.json":
                results = local_completed(directory / "local", meta["ids"], revision, package, baseline)
            else:
                receive.verify_local_receipts(directory, ROOT)
                results = set(load(directory / "completed.json"))
            if results & done:
                raise ValueError("duplicate completed point across runs")
            done.update(results)
    return done


def execute_local(directory, revision, package, ids, baseline, budget):
    worker.atomic_json(directory / "local.json",
                       dict(source=revision, package=package, ids=ids, baseline=baseline))
    worker.atomic_json(directory / "ids.json", ids)
    worker.atomic_json(directory / "baseline.json", baseline)
    with tempfile.TemporaryDirectory(dir=directory, prefix="checkout-") as tmp:
        git("clone", "--quiet", "--shared", "--no-checkout", str(ROOT), tmp)
        git("-C", tmp, "checkout", "--quiet", "--detach", revision)
        code = worker.execute(Path(tmp), directory / "ids.json", directory / "baseline.json",
                              directory / "local", package, budget)
    if code not in (0, worker.EXIT_BUDGET, 4):
        raise RuntimeError(f"local execution failed ({code})")
    done = local_completed(directory / "local", ids, revision, package, baseline)
    if code == 0 and len(done) != len(ids):
        raise ValueError("local completion does not match the receipts")
    return code, done


def run(args):
    if not args.head and route.working_tree_dirty(ROOT):
        raise ValueError("pass --head explicitly for a committed snapshot when the tree is dirty")
    revision = route.resolve_commit(ROOT, args.head or "HEAD")
    changes = None if args.full else route.git_changed_paths(ROOT, args.base, revision)
    ids = route.read_ids(args.ids) if args.ids else covered_ids(args.plan, revision, args.package)
    baseline = worker.load_baseline(args.baseline, args.package)
    done = prior_results(args.resume, revision, args.package, baseline)
    costs = route.load_durations(args.durations)
    plan = route.build_plan(ids, changes, full=args.full, completed=done, durations=costs,
                            shards=args.shards, budget_minutes=args.minutes,
                            startup_seconds=args.startup_seconds, fallback_seconds=args.estimate_seconds)
    directory = args.dir.resolve()
    shards = [s["ids"] for s in plan["shards"] if s["ids"]]
    pending = [raw for s in shards for raw in s]
    check_ids(pending, revision, args.package)
    directory.mkdir(parents=True, exist_ok=False)
    worker.atomic_json(directory / "plan.json", dict(plan, source=revision, package=args.package))
    print(plan["executor"], len(pending), "points,", round(plan["estimated_seconds"], 2), "seconds")
    if not pending or not args.execute:
        return 0
    if plan["executor"] == "local":
        code, accepted = execute_local(directory, revision, args.package, pending, baseline, args.minutes * 60)
        if code != worker.EXIT_BUDGET:
            return code
        pending = [raw for raw in pending if raw not in accepted]
        if not pending:
            return 0
        shards = route.balanced_shards(pending, costs, budget_minutes=args.minutes,
                                       fallback_seconds=args.estimate_seconds, shards=args.shards)
        worker.atomic_json(directory / "handoff.json", dict(remaining=pending, completed=sorted(accepted)))
    if not args.publish:
        print("Actions required; use --execute --publish to send the snapshot")
        return worker.EXIT_BUDGET
    info = make_job(directory, revision, args.package, baseline, shards)
    publish(directory, info, args.gh)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument("--ids", type=Path)
    inputs.add_argument("--plan", type=Path, help="workspace JSONL coverage plan")
    for name in ("baseline", "dir"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--package", required=True)
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument("--base")
    scope.add_argument("--full", action="store_true", help="all supplied points of this package")
    parser.add_argument("--head")
    parser.add_argument("--minutes", type=float, default=30)
    parser.add_argument("--estimate-seconds", type=float, default=route.DEFAULT_POINT_SECONDS)
    parser.add_argument("--startup-seconds", type=float, default=0)
    parser.add_argument("--durations", type=Path)
    parser.add_argument("--shards", type=int)
    parser.add_argument("--resume", action="append", type=Path, default=[])
    parser.add_argument("--execute", action="store_true", help="run locally within budget")
    parser.add_argument("--publish", action="store_true", help="allow sending the source tree and job to public origin")
    parser.add_argument("--gh", default=shutil.which("gh") or "gh.exe")
    args = parser.parse_args()
    if args.publish and not args.execute:
        parser.error("--publish requires --execute")
    try:
        return run(args)
    except (ValueError, OSError, RuntimeError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
