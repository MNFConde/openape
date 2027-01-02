"""校验混合压测的计数恒等式，并输出每轮数据与三轮中位数。"""
import argparse
import csv
import json
import math
from pathlib import Path
from statistics import mean, median

CASES = [(500, "mixed"), (1000, "mixed"), (2000, "mixed"), (1000, "daq"), (1000, "poll")]


def rows(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        return list(csv.DictReader(stream))


def verify(events, size, mode):
    can = size * 6 // 10
    daq = {"daq": size - can, "poll": 0, "mixed": size * 3 // 10}[mode]
    per_tick = dict(can_rx=can, can_hit=can // 4, dto=(daq + 2) // 3, poll_pairs=size - can - daq)
    previous = 199
    for event in events:
        tick = event["tick"]
        count = tick - previous
        bursts = sum(t % 100 == 50 for t in range(previous + 1, tick + 1))
        if not 0 <= count == event["consumed"] or tick >= 800:
            raise ValueError(f"采样序号与消费数不符 {tick}")
        if not 0 <= event["deadline_misses"] <= count or event["interval_us"] <= 0:
            raise ValueError(f"时间异常 {tick}")
        if event["verified"] != bursts * 16 or bool(event["burst_age_us"]) != bool(bursts):
            raise ValueError(f"标定读回计数不符 {tick}")
        for key, expected in per_tick.items():
            if event[key] != expected * count:
                raise ValueError(f"{key} 计数不符 {tick}")
        previous = tick
    if previous != 799:
        raise ValueError("未收到完整的 600 周期")
    return per_tick


def percentile(values, fraction):
    return sorted(values)[math.ceil(len(values) * fraction) - 1] / 1000


def summarize(folder, size, mode):
    events = [{k: int(v) for k, v in row.items()} for row in rows(folder / "callbacks.csv")]
    counts = verify(events, size, mode)
    samples = rows(folder / "samples.csv")
    report = json.loads((folder / "report.json").read_text(encoding="utf-8-sig"))
    if report["collection"]["status"] != "complete" or [int(x["sampleIndex"]) for x in samples] != [1, 2, 3, 4]:
        raise ValueError(f"计数器缺测 {folder}")
    intervals = [e["interval_us"] for e in events]
    # 每个采集周期从计划时刻到 UI 完成消费，批内相邻样本相差 10 ms。
    delays = [e["age_us"] + 10000 * i for e in events for i in range(e["consumed"])]
    bursts = [e["burst_age_us"] for e in events if e["verified"]]
    gpu = [float(x["gpuTargetMaxEnginePercent"]) for x in samples if x["gpuTargetStatus"] == "measured"]
    watts = None
    if (folder / "package.csv").exists():
        first, last = rows(folder / "package.csv")
        elapsed = int(last["Timestamp_Sys100NS"]) - int(first["Timestamp_Sys100NS"])
        energy = int(last["Energy"]) - int(first["Energy"])
        if elapsed > 0 and energy > 0:
            # 本机 RAPL 包级计数按 pWh 估算，时间刻度 100 ns，包含后台负载。
            watts = energy * 0.036 / elapsed
    return dict(**counts, callbacks=len(events), p50_ms=percentile(intervals, .50),
                p95_ms=percentile(intervals, .95), p99_ms=percentile(intervals, .99),
                over_33ms=sum(t * 30 > 1000000 for t in intervals),
                delay95_ms=percentile(delays, .95), burst_max_ms=max(bursts) / 1000,
                late=sum(x["deadline_misses"] for x in events),
                cpu_pct=mean(float(x["targetCpuPercentOfLogicalProcessors"]) for x in samples),
                memory_mib=mean(int(x["targetWorkingSetBytes"]) for x in samples) / 2**20,
                gpu_samples=len(gpu), gpu_pct=mean(gpu) if len(gpu) == 4 else None,
                package_est_w=watts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--rounds", type=int, choices=(1, 2, 3), default=3)
    args = parser.parse_args()
    results = []
    for size, mode in CASES:
        for gui in ("egui", "gpui"):
            runs = []
            for number in range(1, args.rounds + 1):
                folder = args.directory / f"{gui}-{size}-{mode}-{number}"
                values = summarize(folder, size, mode)
                runs.append(values)
                results.append(dict(gui=gui, signals=size, mode=mode, run=number, **values))
            print(size, mode, gui, {k: round(median(x[k] for x in runs), 3)
                                    for k in runs[0] if all(x[k] is not None for x in runs)})
    with (args.directory / "results.csv").open("w", encoding="utf8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=results[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(results)


if __name__ == "__main__":
    main()
