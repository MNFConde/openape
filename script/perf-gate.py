#!/usr/bin/env python3
"""M5-19。0 通过，20 请求固定机复测，21 确认回归，其他非零值为不可判定。"""

import argparse
import json
import math
import os
import platform
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ("daq_layout_decode", "header_mode_unwrap_all", "encode_row")
CASES = {
    "daq_layout_decode/classic_4_signals_7B",
    "daq_layout_decode/can_fd_10_signals_63B",
    "header_mode_unwrap_all/headered_16_messages",
    "mf4_encode_row/8_channels",
}
LIMIT = 1.15
NOISE = 1.10


def estimates(directory):
    files = {p.parents[1].relative_to(directory).as_posix(): p
             for p in directory.glob("**/new/estimates.json")}
    if files.keys() != CASES:
        raise ValueError(f"基准集变化或数据缺失：{CASES ^ files.keys()}")
    values = {}
    for case, path in files.items():
        if path.is_symlink() or path.resolve() != path:
            raise ValueError(f"不接受链接：{path}")
        ns = json.loads(path.read_text())["median"]["point_estimate"]
        if type(ns) not in (int, float) or not math.isfinite(ns) or ns <= 0:
            raise ValueError(f"{case} 中位数无效：{ns}")
        values[case] = ns
    return values


def evaluate(rounds, confirm):
    if len(rounds) != 3:
        raise ValueError("必须有三轮配对数据")
    retry = False
    regression = False
    for name in sorted(CASES):
        base = [r["baseline"][name] for r in rounds]
        head = [r["current"][name] for r in rounds]
        ratios = [b / a for a, b in zip(base, head)]
        noisy = any(max(v) / min(v) > NOISE for v in (base, head))
        over = [ratio > LIMIT for ratio in ratios]
        print(name, "耗时比", [round(x, 3) for x in ratios], "噪声", noisy)
        if noisy:
            retry = True
        elif any(a and b for a, b in zip(over, over[1:])):
            regression = True
        elif any(over):
            retry = True
    if regression:
        return 21
    if retry:
        return 22 if confirm else 20
    return 0


def sample(repo, smoke):
    # 每次使用空目录，避免复用 runner 缓存中上一次产生的估算值。
    with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as directory:
        cmd = ["cargo", "bench", "--locked"]
        for target in TARGETS:
            cmd.extend(["--bench", target])
        cmd.extend(["--", "--noplot"])
        if smoke:
            cmd.extend(["--warm-up-time", "1", "--measurement-time", "1", "--sample-size", "10"])
        subprocess.run(cmd, cwd=repo, check=True, env={**os.environ, "CRITERION_HOME": directory})
        return estimates(Path(directory))


def version(repo):
    return subprocess.check_output(["rustc", "-Vv"], cwd=repo, text=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=["smoke", "nightly", "confirm"])
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    (ROOT / "tmp").mkdir(exist_ok=True)
    if args.profile == "smoke":
        print(sample(ROOT, True))
        return 0
    if not args.baseline or not args.report:
        parser.error("夜间对比需提供 --baseline 和 --report")
    repos = {"baseline": args.baseline.resolve(), "current": ROOT}
    if version(ROOT) != version(repos["baseline"]):
        raise ValueError("基准与当前 rustc 版本不同，请先重建基线")
    report = {"rustc": version(ROOT), "platform": platform.platform(), "rounds": []}
    for key, repo in repos.items():
        report[key] = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    for i in range(3):
        order = list(repos) if i % 2 == 0 else reversed(repos)
        report["rounds"].append({key: sample(repos[key], False) for key in order})
        args.report.write_text(json.dumps(report, indent=2))
    return evaluate(report["rounds"], args.profile == "confirm")


if __name__ == "__main__":
    raise SystemExit(main())
