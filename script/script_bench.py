#!/usr/bin/env python3
"""M9-03.10/11 三档脚本基准驱动。

一轮一个子进程（独立轮次），默认 5 轮：先 2 秒预热，再跑满 10000 拍，逐批核对
全量输入/输出/末状态并排空。三档口径与 todo M9-03.10 一致，档位定义在
`crates/script/examples/script_bench.rs` 里，本脚本只负责起进程、收原始 JSON 与
汇总最差轮余量。

用法：
    python3 script/script_bench.py run --exe <script_bench> --worker <worker 二进制>
                                      --out tmp/script-bench/linux
    python3 script/script_bench.py run --exe ... --rounds 3 --only bench
    python3 script/script_bench.py summary tmp/script-bench/linux
"""

import argparse
import json
import statistics
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# (档位, 模式, 引擎, 拍数, 参数) —— 逐帧模式用较少拍数，见 docs/17-script.md 的说明。
MATRIX = [
    ("bench", "batch", "inproc", 10000, []),
    ("bench", "batch", "worker", 10000, []),
    ("bench", "frame", "inproc", 1000, ["--frame"]),
    ("bench", "frame", "worker", 1000, ["--frame"]),
    ("real", "batch", "inproc", 10000, ["--batch-writes", "20"]),
    ("real", "batch", "worker", 10000, ["--batch-writes", "20"]),
    ("pressure", "batch", "inproc", 10000, []),
    ("pressure", "batch", "worker", 10000, []),
]


def run_round(exe, worker, tier, mode, engine, ticks, extra, warmup_ms, cache_dir):
    args = [
        str(exe),
        "--tier", tier,
        "--engine", engine,
        "--ticks", str(ticks),
        "--warmup-ms", str(warmup_ms),
        "--worker", str(worker),
        *extra,
    ]
    if cache_dir:
        args += ["--cache-dir", str(cache_dir)]
    done = subprocess.run(args, cwd=ROOT, text=True, capture_output=True, timeout=600)
    if done.returncode != 0:
        raise RuntimeError(f"{' '.join(args)} 失败：{done.stderr.strip()[:400]}")
    return json.loads(done.stdout.strip().splitlines()[-1])


def summarize(rows):
    """按（档位，模式，引擎）汇总：取最差轮的余量与最差的 p99。"""
    buckets = {}
    for row in rows:
        key = (row["tier"], row["mode"], row["engine"])
        buckets.setdefault(key, []).append(row)
    summary = []
    for (tier, mode, engine), items in sorted(buckets.items()):
        margins = [item["margin"] for item in items]
        p99s = [item["p99_us"] for item in items]
        summary.append({
            "tier": tier,
            "mode": mode,
            "engine": engine,
            "rounds": len(items),
            "ticks": items[0]["ticks"],
            "throughput_median": statistics.median([i["throughput_tps"] for i in items]),
            "margin_worst": min(margins),
            "margin_best": max(margins),
            "p50_median": statistics.median([i["p50_us"] for i in items]),
            "p99_worst": max(p99s),
            "max_worst": max(i["max_us"] for i in items),
            "cross_tick_ratio_worst": max(i["cross_tick_ratio"] for i in items),
            "mismatches": sum(i["mismatches"] for i in items),
            "drained": all(i["drained"] for i in items),
            "rss_peak_kb": max(i["rss_peak_kb"] for i in items),
            "cpu_percent_median": statistics.median([i["cpu_percent"] for i in items]),
            "pass": min(margins) > 0 and all(i["drained"] for i in items)
            and sum(i["mismatches"] for i in items) == 0,
        })
    return summary


def cmd_run(args):
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    exe = Path(args.exe)
    worker = Path(args.worker)
    cache_dir = out / "cache"
    rows = []
    for tier, mode, engine, ticks, extra in MATRIX:
        if args.only and tier != args.only:
            continue
        for round_no in range(1, args.rounds + 1):
            row = run_round(exe, worker, tier, mode, engine, ticks, extra,
                            args.warmup_ms, cache_dir if args.cache else None)
            row["round"] = round_no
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
    def size_of(path):
        try:
            return Path(path).stat().st_size
        except OSError:
            # 跨平台跑时 worker 可能给的是 Windows 路径，Linux 侧看不到。
            return 0

    sizes = {
        "script_bench_bytes": size_of(exe),
        "worker_bytes": size_of(worker),
    }
    (out / "sizes.json").write_text(json.dumps(sizes, indent=2), encoding="utf-8")
    print("\n汇总：")
    for item in summary:
        print(
            f"{item['tier']:8s} {item['mode']:5s} {item['engine']:6s} "
            f"轮数={item['rounds']} 中位吞吐={item['throughput_median']:.0f}/s "
            f"最差余量={item['margin_worst']:.2f} p50={item['p50_median']:.0f}µs "
            f"最差p99={item['p99_worst']}µs 跨拍={item['cross_tick_ratio_worst']:.4f} "
            f"错漏={item['mismatches']} 排空={item['drained']} 通过={item['pass']}"
        )
    print(f"\n原始数据：{out / 'raw.jsonl'}；汇总：{out / 'summary.json'}")
    # 主判据是每拍批处理；逐帧（尤其经工作进程）只作并列登记，不参与放行判定。
    main_ok = all(item["pass"] for item in summary if item["mode"] == "batch")
    frame_worst = [item for item in summary if item["mode"] == "frame"]
    if frame_worst:
        print("\n逐帧登记（非主判据）：" + "；".join(
            f"{item['tier']}/{item['engine']} 最差余量 {item['margin_worst']:.2f} "
            f"{'通过' if item['pass'] else '未达目标负载，仅登记'}"
            for item in frame_worst
        ))
    return 0 if main_ok else 1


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
    run.add_argument("--warmup-ms", type=int, default=2000)
    run.add_argument("--only", default="")
    run.add_argument("--cache", action="store_true")
    run.set_defaults(func=cmd_run)
    summary = sub.add_parser("summary")
    summary.add_argument("path")
    summary.set_defaults(func=cmd_summary)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
