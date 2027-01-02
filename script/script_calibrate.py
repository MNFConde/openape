#!/usr/bin/env python3
"""M9-03.09 脚本宿主资源标定驱动。

一个模式一轮、一轮一个子进程：`empty`/`cold`/`warm`/`steady`/`coexist` 各跑
5 轮，`limit`（预算超限、看门狗超时、进程回收）单跑一次。每轮收一行 JSON，
写 `raw.jsonl` + 汇总 `summary.json`（含机器、工具链、构建档与日期，便于复查）。

`cold` 用一次性空缓存目录（每轮先删），`warm`/`steady`/`coexist` 用同一份已
预热的缓存（命中即不再编译）；`--clean-cache` 控制是否在跑 `cold` 前清缓存。

用法：
    python3 script/script_calibrate.py run --exe <script_calibrate>
        --worker <worker 二进制> --out tmp/script-calib/linux
"""

import argparse
import datetime
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# (模式, 是否要求缓存命中, 额外参数)
MATRIX = [
    ("empty", None, []),
    ("cold", False, []),
    ("warm", True, []),
    ("steady", True, []),
    ("coexist", True, []),
]

# 汇总里要取范围与中位的键（按各模式实际有的取，没有就跳过）。
RANGE_KEYS = [
    "load_us",
    "warm_us",
    "measure_us",
    "latency_p50_us",
    "latency_p99_us",
    "latency_max_us",
    "tree_peak_rss_kb",
    "tree_rss_kb",
    "total_ms",
    "coexist_ready_us",
    "coexist_us",
]


def run_once(exe, worker, mode, extra, cache_dir, ticks, warmup_ms, timeout):
    args = [
        str(exe),
        "--mode", mode,
        "--worker", str(worker),
        "--ticks", str(ticks),
        "--warmup-ms", str(warmup_ms),
        "--cache-dir", str(cache_dir),
        *extra,
    ]
    done = subprocess.run(args, cwd=ROOT, text=True, capture_output=True, timeout=timeout)
    if done.returncode != 0:
        raise RuntimeError(f"{' '.join(args)} 失败：{done.stderr.strip()[:400]}")
    return json.loads(done.stdout.strip().splitlines()[-1])


def summarize(rows):
    buckets = {}
    for row in rows:
        buckets.setdefault(row["mode"], []).append(row)
    summary = []
    for mode, items in sorted(buckets.items()):
        entry = {"mode": mode, "rounds": len(items), "ok": all(i.get("ok") for i in items)}
        for key in RANGE_KEYS:
            values = [i[key] for i in items if key in i and i[key]]
            if not values:
                continue
            entry[key] = {
                "min": min(values),
                "median": statistics.median(values),
                "max": max(values),
            }
        for flag in ("cache_hit", "switched", "after_swap_ok", "pid_reclaimed",
                     "resumed_after_kill", "budget_code", "watchdog_code",
                     "rss_source", "tree_procs"):
            values = [i[flag] for i in items if flag in i]
            if values:
                entry[flag] = values[0] if len(set(map(str, values))) == 1 else values
        counters = {}
        for item in items:
            for key, value in (item.get("counters") or {}).items():
                counters[key] = counters.get(key, 0) + value
        if counters:
            entry["counters_total"] = counters
        summary.append(entry)
    return summary


def machine_info():
    info = {
        "date": datetime.date.today().isoformat(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "python": platform.python_version(),
    }
    cpu = ""
    try:
        text = Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
        match = re.search(r"model name\s*:\s*(.+)", text)
        if match:
            cpu = match.group(1).strip()
        info["cpus"] = len(re.findall(r"^processor\s*:", text, re.M))
    except OSError:
        pass
    if cpu:
        info["cpu"] = cpu
    else:
        try:
            out = subprocess.run(
                ["powershell.exe", "-NoProfile", "-Command",
                 "(Get-CimInstance Win32_Processor).Name"],
                text=True, capture_output=True, timeout=60,
            )
            name = out.stdout.strip()
            if name:
                info["cpu"] = name
        except (OSError, subprocess.SubprocessError):
            pass
    try:
        out = subprocess.run(["rustc", "--version"], text=True,
                             capture_output=True, timeout=60)
        info["rustc"] = out.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return info


def cmd_run(args):
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    exe = Path(args.exe)
    worker = Path(args.worker)
    cache_dir = out / "cache"
    rows = []
    for mode, want_hit, extra in MATRIX:
        if args.only and mode != args.only:
            continue
        for round_no in range(1, args.rounds + 1):
            if mode == "cold":
                # 冷编译：每轮都从空缓存起。
                if cache_dir.exists() and args.clean_cache:
                    shutil.rmtree(cache_dir)
            row = run_once(exe, worker, mode, extra, cache_dir,
                           args.ticks, args.warmup_ms, args.timeout)
            # coexist 走两份制品，不报 cache_hit；有该字段时才核。
            if want_hit is not None and "cache_hit" in row \
                    and bool(row["cache_hit"]) != want_hit:
                raise RuntimeError(f"{mode} 第 {round_no} 轮缓存命中与预期不符：{row}")
            row["round"] = round_no
            rows.append(row)
            print(json.dumps(row, ensure_ascii=False), flush=True)

    if not args.only or args.only == "limit":
        row = run_once(exe, worker, "limit", [], cache_dir,
                       args.ticks, args.warmup_ms, args.timeout)
        row["round"] = 1
        rows.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)

    (out / "raw.jsonl").write_text(
        "\n".join(json.dumps(row, ensure_ascii=False) for row in rows) + "\n",
        encoding="utf-8",
    )
    summary = summarize(rows)
    (out / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    info = machine_info()
    info["exe_bytes"] = exe.stat().st_size if exe.exists() else 0
    info["worker_bytes"] = worker.stat().st_size if worker.exists() else 0
    info["profile"] = args.profile
    info["ticks"] = args.ticks
    info["warmup_ms"] = args.warmup_ms
    (out / "machine.json").write_text(
        json.dumps(info, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    print("\n汇总：")
    all_ok = True
    for item in summary:
        if not item["ok"]:
            all_ok = False
        peak = item.get("tree_peak_rss_kb", {})
        peak_text = (
            f"{peak['min']}~{peak['max']} KB（中位 {peak['median']:.0f}）"
            if peak else "n/a"
        )
        load = item.get("load_us", {})
        load_text = f"{load['min']}~{load['max']} µs" if load else "n/a"
        print(
            f"{item['mode']:8s} 轮数={item['rounds']} 装载={load_text} "
            f"进程树峰值RSS={peak_text} ok={item['ok']}"
        )
    print(f"\n原始数据：{out / 'raw.jsonl'}；汇总：{out / 'summary.json'}")
    return 0 if all_ok else 1


def cmd_summary(args):
    rows = [
        json.loads(line)
        for line in Path(args.path).read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    for item in summarize(rows):
        print(json.dumps(item, ensure_ascii=False))
    return 0


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    run = sub.add_parser("run")
    run.add_argument("--exe", required=True)
    run.add_argument("--worker", required=True)
    run.add_argument("--out", required=True)
    run.add_argument("--rounds", type=int, default=5)
    run.add_argument("--ticks", type=int, default=200)
    run.add_argument("--warmup-ms", type=int, default=500)
    run.add_argument("--timeout", type=int, default=180)
    run.add_argument("--profile", default="release")
    run.add_argument("--only", default="")
    run.add_argument("--clean-cache", action="store_true")
    run.set_defaults(func=cmd_run)
    summary = sub.add_parser("summary")
    summary.add_argument("path")
    summary.set_defaults(func=cmd_summary)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
