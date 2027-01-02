"""Offline verification of paired Windows CPU windows. No ETW privileges needed."""

import argparse
import hashlib
import json
import math
import re
import sys
from pathlib import Path

TIERS = ("collect_only", "subscribe", "script", "record")
VERSIONS = ("base", "current")
ROUNDS = range(1, 6)
CPU = ("daemon_cpu_percent", "server_cpu_percent", "total_cpu_percent")
RATES = ("daemon_rate_fps", "sim_rate_fps")
ROLES = {"daemon", "client", "sim", "worker", "recorder"}
ERRORS = ("discontinuity", "invalid_tid", "out_of_order", "events_lost", "buffers_lost")


def require(value, message):
    if not value:
        raise ValueError(message)


def positive(x):
    return type(x) in (int, float) and math.isfinite(x) and x > 0


def sim_startup_mask(cores, measured):
    """Allow both siblings of the same reserved physical core before the first DTO."""
    for siblings in cores:
        if len(set(siblings)) == 2 and measured in (1 << cpu for cpu in siblings):
            return sum(1 << cpu for cpu in set(siblings))
    raise ValueError("sim measurement needs one reserved logical processor")


def measure(row, masks, duration):
    """Rebuild time from per-processor QPC ticks, independently of rounded CPU fields."""
    etw = row["etw"]
    start, stop = row["win_samples"]
    require(row["tier"] in TIERS, "unknown tier")
    require(row["status"] == "ok" and all(etw[k] == 0 for k in ERRORS), "trace failure")
    require(start["qpc"] == etw["qpc_start"] and stop["qpc"] == etw["qpc_stop"],
            "different sampling boundaries")
    span = stop["qpc"] - start["qpc"]
    require(row["window"]["requested_duration_seconds"] == duration and
            positive(etw["freq"]) and duration <= span / etw["freq"] <= duration * 1.1,
            "invalid duration")
    active = {"daemon", "sim", "client"}
    if row["tier"] == "script":
        active.add("worker")
    if row["tier"] == "record":
        active.add("recorder")
    require(set(etw["roles"]) == ROLES and
            set(start["processes"]) == set(stop["processes"]) == active, "missing role")
    cpu = {}
    pids = set()
    used = 0
    for name, trace in etw["roles"].items():
        if name not in active:
            require(trace["pid"] == trace["ticks"] == trace["slices"] == 0 and
                    not trace["by_cpu"], "unexpected process")
            continue
        pid = trace["pid"]
        require(type(pid) is int and pid > 0 and pid not in pids, "duplicate or invalid pid")
        pids.add(pid)
        mask = masks[name]
        require(type(mask) is int and 0 < mask < 2**64 and not used & mask, "overlapping affinity")
        used |= mask
        cores = {i for i in range(mask.bit_length()) if mask & (1 << i)}
        require(cores <= set(etw["covered"]), "uncovered CPU")
        for sample in (start, stop):
            proc = sample["processes"][name]
            require(proc["pid"] == pid and proc["mask"] == mask and
                    proc["priority"] == 0x8000 and set(proc["cpu"]) == cores,
                    "process identity, affinity or priority changed")
        by_cpu = trace["by_cpu"]
        require(set(by_cpu) <= set(map(str, cores)) and
                all(type(x) is int and 0 < x <= span for x in by_cpu.values()) and
                positive(trace["slices"]) and positive(trace["ticks"]) and
                sum(by_cpu.values()) == trace["ticks"], "invalid scheduling intervals")
        cpu[name] = 100 * trace["ticks"] / span
    counts = row["counts"]
    require(counts["sim_dropped"] == counts["daemon_dropped_frames"] == 0 and
            positive(counts["daemon_received"]) and positive(counts["sim_sent"]), "frame loss")
    # 32 DTOs per millisecond. The simulator and daemon are queried in sequence.
    # Bound endpoint skew without treating their snapshot difference as packet loss.
    require(abs(counts["sim_rate_fps"] - 32000) <= 320 and
            abs(counts["daemon_received"] - counts["sim_sent"]) * 100 <= counts["sim_sent"],
            "unexpected offered load or send/receive mismatch")
    seconds = row["sample_seconds"]
    for metric, counter in zip(RATES, ("daemon_received", "sim_sent")):
        require(positive(seconds) and abs(seconds - span / etw["freq"]) < 0.1 and
                math.isclose(counts[metric], counts[counter] / seconds, rel_tol=0.0001),
                "unexpected frame rate")
    if row["tier"] == "subscribe":
        sub = row["subscription"]
        require(sub["gap_skipped"] == sub["gap_notices"] == 0 and sub["events"] > 0
                and not sub["ended_early"] and not sub["error"], "subscription failure")
    if row["tier"] == "script":
        script = row["script"]
        require(script["consistent"] and script["events_gap"] == script["script_added_loss"] == 0
                and script["units_in"] == script["units_committed"] > 0, "script failure")
    if row["tier"] == "record":
        rec = row["recording"]
        stats = rec["stats"]
        require(rec["status"] == "ok" and rec["output_exists"] and rec["exit_code"] == 0 and
                stats["received"] == stats["written"] > 0 and
                stats["dropped_backpressure"] == stats["decode_errors"] == 0, "recording failure")
    before = start["processes"]["daemon"]
    after = stop["processes"]["daemon"]
    cycles = after["cycles"] - before["cycles"]
    require(positive(cycles) and after["cpu100ns"] >= before["cpu100ns"], "invalid counter")
    return {
        CPU[0]: cpu["daemon"],
        CPU[1]: cpu["daemon"] + cpu["sim"] + cpu.get("worker", 0),
        CPU[2]: sum(cpu.values()),
        **{k: counts[k] for k in RATES},
        "cycles_per_frame": cycles / counts["daemon_received"],
        "process_time_percent": (after["cpu100ns"] - before["cpu100ns"]) * etw["freq"] / span / 1e5,
    }


def compare(base, current, rate=False):
    require(len(base) == len(current) == len(ROUNDS) and all(map(positive, base + current)),
            "missing, zero or non-finite measurement")
    spread = [max(v) / min(v) for v in (base, current)]
    # Compare cost per frame (inverse throughput) in the same direction as CPU.
    ratios = [a / b if rate else b / a for a, b in zip(base, current)]
    excess = [x > 1.15 for x in ratios]
    if max(spread) > 1.10:
        decision = "noise"
    elif any(a and b for a, b in zip(excess, excess[1:])):
        decision = "regression"
    elif any(excess):
        decision = "retest"
    else:
        decision = "pass"
    return dict(spread=spread, paired=ratios, decision=decision)


def evaluate(rows, masks, duration):
    expected = [(v, i, tier) for i in ROUNDS for v in VERSIONS for tier in TIERS]
    require([(r["variant"], r["round"], r["tier"]) for r in rows] == expected,
            "expected five complete alternating pairs in order")
    require(len({r["window"]["warmup_seconds"] for r in rows}) == 1
            and positive(rows[0]["window"]["warmup_seconds"]), "inconsistent warmup")
    require(len({r["etw"]["freq"] for r in rows}) == 1, "clock frequency changed")
    require(all(a["etw"]["qpc_stop"] < b["etw"]["qpc_start"]
                for a, b in zip(rows, rows[1:])), "duplicate or overlapping windows")
    values = {v: {t: [] for t in TIERS} for v in VERSIONS}
    for row in rows:
        values[row["variant"]][row["tier"]].append(measure(row, masks, duration))
    comparisons = {}
    for tier in TIERS:
        comparisons[tier] = {}
        for metric in CPU + RATES:
            series = [[x[metric] for x in values[v][tier]] for v in VERSIONS]
            comparisons[tier][metric] = compare(*series, rate=metric in RATES)
    increments = {}
    for v, data in values.items():
        increments[v] = {
            tier: {key: [x[key] - y[key] for x, y in zip(data[tier], data[TIERS[0]])]
                   for key in CPU} for tier in TIERS[1:]
        }
    passed = all(cell["decision"] == "pass" for t in comparisons.values() for cell in t.values())
    return dict(passed=passed, comparisons=comparisons, increments=increments, measurements=values)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_files(inputs, files):
    for key, path in files.items():
        require(inputs["paths"][key] == digest(path), f"fixture changed: {key}")


def check_inputs(inputs):
    """Check recorded identities. Package manifests are verified at capture time."""
    paths = inputs["paths"]
    for name in ("perf_udp.exe", "rec26.exe", "link-adapter.lua", "tmp/matrix.py",
                 "script/script_link.py"):
        require(re.fullmatch("[0-9a-f]{64}", paths[name]), f"invalid fixture digest: {name}")
    for version in VERSIONS:
        for name in ("COMMIT", "openape.exe", "openaped.exe", "openape-script-worker.exe",
                     "SHA256SUMS"):
            key = f"{version}/{name}"
            require(re.fullmatch("[0-9a-f]{64}", paths[key]), f"invalid input digest: {key}")
    require(paths["base/COMMIT"] != paths["current/COMMIT"], "same version in both slots")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--seconds", type=int, choices=(10, 30), required=True)
    args = parser.parse_args()
    folder = args.directory
    inputs = json.loads((folder / "inputs.json").read_text(encoding="utf8"))
    check_inputs(inputs)
    done = json.loads((folder / "done.json").read_text(encoding="utf8"))
    require(done["clean"] is True, "incomplete run")
    with (folder / f"raw-{args.seconds}.jsonl").open(encoding="utf8") as f:
        result = evaluate([json.loads(line) for line in f], inputs["affinity_masks"], args.seconds)
    print(json.dumps(result, indent=2, allow_nan=False))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, TypeError, KeyError, ArithmeticError) as exc:
        sys.exit(f"invalid ETW evidence: {exc}")
