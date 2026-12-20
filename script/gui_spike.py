"""在 tmp 隔离原型依赖，Windows 下可限时采样或运行性能探针。"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
GUI = ROOT / "spikes/gui"
TMP = ROOT / "tmp"
PROBES = ROOT / "script/gui_bench"


def main():
    configs = tomllib.loads((ROOT / "Cargo.toml").read_text("utf8"))["workspace"]["metadata"]["gui"]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=configs)
    parser.add_argument("action", choices=["check", "test", "build", "frames", "bench", "show"])
    parser.add_argument("--target")
    parser.add_argument("--power-csv", type=Path)
    parser.add_argument("--presentmon", type=Path)
    args = parser.parse_args()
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
    (folder / "Cargo.toml").write_text(manifest, encoding="utf8")
    for src in (GUI / "workload.rs", GUI / "capture.txt", GUI / args.name / "main.rs"):
        shutil.copy2(src, folder)
    command = ["cargo", args.action if args.action in ("check", "test") else "build"]
    lock = GUI / args.name / "Cargo.lock"
    if lock.exists():
        shutil.copy2(lock, folder)
        command.append("--locked")
    if args.target:
        command.extend(["--target", args.target])
    target = TMP / "gui-target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
    subprocess.run(command, cwd=folder, env=env, check=True)
    if args.action in ("check", "test", "build"):
        return
    if os.name != "nt":
        parser.error("运行窗口请使用 Windows Python，交叉构建可用 build")
    binary = target / (args.target or "") / "debug" / (config["binary"] + ".exe")
    launch = [binary, "--demo", GUI / "capture.txt"]
    if args.action == "show":
        subprocess.run(launch, check=True)
    elif args.action == "frames":
        log = folder / "frames.txt"
        log.unlink(missing_ok=True)
        env["OPENAPE_FRAME_LOG"] = str(log)
        subprocess.run(launch, env=env, check=True, timeout=90)
        values = sorted(map(int, log.read_text().splitlines()))
        if len(values) != 300 or min(values) <= 0:
            raise ValueError("采样不完整")
        print("p50 / p95 (us)", values[149], values[284])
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
