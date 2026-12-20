"""在 tmp 隔离原型依赖，Windows 下可限时采样或运行性能探针。"""
import argparse
import csv
from statistics import mean, median
import os
from pathlib import Path
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
GUI = ROOT / "spikes/gui"
TMP = ROOT / "tmp"
PROBES = ROOT / "script/gui_bench"


def frame_percentiles(path):
    values = sorted(map(int, path.read_text().splitlines()))
    if len(values) != 300 or min(values) <= 0:
        raise ValueError(f"{path} 需要 300 个正数")
    return values[149], values[284]


def summarize(folder):
    """按轮求分位数和计数器均值，再对三轮取中位数。"""
    results = []
    for index in range(1, 4):
        run = folder / f"run-{index}"
        p50, p95 = frame_percentiles(run / "frames-us.txt")
        with (run / "samples.csv").open(encoding="utf-8-sig", newline="") as stream:
            rows = list(csv.DictReader(stream))
        if [int(row["sampleIndex"]) for row in rows] != list(range(1, 11)):
            raise ValueError(f"{run} 需要连续的 10 次采样")
        cpu = mean(float(row["targetCpuPercentOfLogicalProcessors"]) for row in rows)
        memory = mean(int(row["targetWorkingSetBytes"]) for row in rows) / (1024 * 1024)
        gpu = None
        if all(row["gpuTargetStatus"] == "measured" for row in rows):
            gpu = mean(float(row["gpuTargetMaxEnginePercent"]) for row in rows)
        results.append((p50 / 1000, p95 / 1000, cpu, memory, gpu))
    print("轮次  p50(ms)  p95(ms)  CPU(%)  工作集(MiB)  GPU(%)")
    for index, row in enumerate(results, 1):
        print(index, *(round(x, 3) if x is not None else "缺测" for x in row))
    print("中位数", *(round(median(col), 3) if None not in col else "缺测" for col in zip(*results)))


def main():
    metadata = tomllib.loads((ROOT / "Cargo.toml").read_text("utf8"))["workspace"]["metadata"]
    configs = metadata["gui"]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=configs)
    parser.add_argument("action", choices=["check", "test", "build", "frames", "bench", "show", "summary"])
    parser.add_argument("--target")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--power-csv", type=Path)
    parser.add_argument("--presentmon", type=Path)
    args = parser.parse_args()
    if args.action == "summary":
        summarize(GUI / args.name / "rust-1.100.1")
        return
    if (os.name != "nt" and args.target and "windows" in args.target
            and args.name in ("gpui", "nsh") and args.action == "build"
            and not os.environ.get("GPUI_SHADERS_DIR")):
        parser.error("交叉构建可运行的 D3D11 原型需要 GPUI_SHADERS_DIR，见 script/scripts.md")
    config = configs[args.name]
    folder = TMP / "gui-build" / args.name
    folder.mkdir(parents=True, exist_ok=True)
    manifest = f"""[package]
name = "{config['package']}"
version = "0.1.0"
edition = "2024"
publish = false
[workspace]
[[bin]]
name = "{config['binary']}"
path = "main.rs"
[dependencies]
{config['dependencies']}"""
    mixed = args.name in ("egui", "gpui")
    if mixed:
        manifest += metadata["gui_mixed"]["dependencies"]
    manifest += "\n[features]\nmixed = []\n"
    if mixed:
        manifest += 'default = ["mixed"]\n'
    (folder / "Cargo.toml").write_text(manifest, encoding="utf8")
    for src in (GUI / "workload.rs", GUI / "mixed.rs", GUI / "gui_log.rs", GUI / "capture.txt", GUI / args.name / "main.rs"):
        shutil.copy2(src, folder)
    command = ["cargo", args.action if args.action in ("check", "test") else "build"]
    lock = GUI / args.name / "Cargo.lock"
    if lock.exists():
        shutil.copy2(lock, folder)
        command.append("--locked")
    if args.release:
        command.append("--release")
    if args.target:
        command.extend(["--target", args.target])
    target = TMP / "gui-target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
    subprocess.run(command, cwd=folder, env=env, check=True)
    if args.action in ("check", "test", "build"):
        return
    if os.name != "nt":
        parser.error("运行窗口请使用 Windows Python，交叉构建可用 build")
    binary = target / (args.target or "") / ("release" if args.release else "debug") / (config["binary"] + ".exe")
    launch = [binary, "--demo", GUI / "capture.txt"]
    if args.action == "show":
        subprocess.run(launch, check=True)
    elif args.action == "frames":
        log = folder / "frames.txt"
        log.unlink(missing_ok=True)
        env["OPENAPE_FRAME_LOG"] = str(log)
        subprocess.run(launch, env=env, check=True, timeout=90)
        print("p50 / p95 (us)", *frame_percentiles(log))
    else:
        proc = subprocess.Popen(launch)
        try:
            probe = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                     PROBES / "Invoke-GuiBench.ps1", "-ProcessId", str(proc.pid),
                     "-OutputDirectory", folder / "metrics", "-DurationSeconds", "10",
                     "-WarmupSeconds", "2"]
            if args.power_csv:
                probe.extend(["-PowerCsvPath", args.power_csv.resolve()])
            if args.presentmon:
                probe.extend(["-PresentMonPath", args.presentmon.resolve()])
            subprocess.run(probe, check=True, timeout=120)
        finally:
            proc.terminate()
            proc.wait(timeout=10)


if __name__ == "__main__":
    main()
