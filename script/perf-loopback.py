#!/usr/bin/env python3
"""M5-19 UDP 端到端基线：真实 openaped + sim-ecu，固定负载重复测量（仅 Linux）。"""

import json
import os
import re
import select
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TMP = ROOT / "tmp" / "perf-loopback"
REPORT = TMP / "report.json"
DAEMON = ROOT / "target" / "debug" / "openaped"
CLI = ROOT / "target" / "debug" / "openape"
SIM = ROOT / "target" / "debug" / "examples" / "perf_udp"
RUNS, DURATION, WARMUP = 5, 10.0, 2.0
SAMPLES, SAMPLE_BYTES, SIGNAL_BASE, EVENT_US = 96, 2, 0x1000, 1_000
SAMPLE_ARGS = [x for i in range(SAMPLES) for x in ("--sample", f"0x{SIGNAL_BASE + i * SAMPLE_BYTES:x}:{SAMPLE_BYTES}")]
SUMMARY_KEYS = ("throughput_fps", "daemon_cpu_percent", "sim_cpu_percent", "combined_cpu_percent", "udp_rx_drops")


def run_cmd(args, timeout=30):
    return subprocess.run(args, cwd=ROOT, text=True, capture_output=True, check=True, timeout=timeout).stdout


def try_text(args):
    try:
        return run_cmd(args).strip()
    except (OSError, subprocess.SubprocessError):
        return None


def cpu_seconds(pid):
    text = Path(f"/proc/{pid}/stat").read_text()
    fields = text[text.rfind(")") + 2 :].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def udp_drops(pid):
    # /proc/net/udp 展示整个网络命名空间，按 daemon 持有的 socket inode 过滤。
    process = Path(f"/proc/{pid}")
    sockets = set()
    for entry in (process / "fd").iterdir():
        try:
            sockets.add(os.readlink(entry))
        except FileNotFoundError:
            continue  # 短连接可能刚刚关闭
    rows = (process / "net/udp").read_text().splitlines()[1:]
    drops = [int(row[-1]) for row in map(str.split, rows) if f"socket:[{row[9]}]" in sockets]
    if len(drops) != 1:
        raise RuntimeError(f"预期一个 UDP 采集套接字，找到 {len(drops)} 个")
    return drops[0]


def read_line(proc, timeout=20):
    ready, _, _ = select.select([proc.stdout], [], [], timeout)
    if not ready:
        raise RuntimeError("等待进程输出超时")
    line = proc.stdout.readline().strip()
    if not line:
        proc.wait(timeout=5)
        raise RuntimeError(f"{Path(proc.args[0]).name} 退出：{proc.stderr.read().strip()}")
    return line


def spawn(args):
    return subprocess.Popen(args, cwd=ROOT, env={**os.environ, "RUST_LOG": "error"}, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def stop(proc):
    if proc is None:
        return
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    for pipe in (proc.stdin, proc.stdout, proc.stderr):
        if pipe:
            pipe.close()


def metrics(url):
    return json.loads(run_cmd([str(CLI), "--json", f"--via-daemon={url}", "metrics"], 10))


def measure_once(index):
    sim = daemon = None
    try:
        sim = spawn([str(SIM), "127.0.0.1:0"])
        ready = read_line(sim, 10)
        if not ready.startswith("READY "):
            raise RuntimeError(f"sim-ecu 输出异常：{ready}")
        daemon = spawn([
            str(DAEMON), "--listen", "127.0.0.1:0", "--xcp-udp", ready.split(maxsplit=1)[1],
            "--static-dir", str(ROOT / "ui" / "dist"), "--state-dir", str(TMP / "state"), *SAMPLE_ARGS,
        ])
        match = re.search(r"http://127\.0\.0\.1:\d+", read_line(daemon, 30))
        if match is None:
            raise RuntimeError("daemon 没有输出监听地址")
        url = match.group(0)
        time.sleep(WARMUP)
        cpu0 = (cpu_seconds(daemon.pid), cpu_seconds(sim.pid))
        start = time.monotonic()
        drops = udp_drops(daemon.pid)
        before = metrics(url)
        time.sleep(DURATION)
        after = metrics(url)
        elapsed = time.monotonic() - start
        cpu1 = (cpu_seconds(daemon.pid), cpu_seconds(sim.pid))
        frames = int(after["daq_frames_total"]) - int(before["daq_frames_total"])
        if frames <= 0:
            raise RuntimeError("采样期间没有收到 DAQ 帧")
        daemon_cpu = (cpu1[0] - cpu0[0]) / elapsed * 100
        sim_cpu = (cpu1[1] - cpu0[1]) / elapsed * 100
        return {
            "run": index, "throughput_fps": frames / elapsed,
            "daemon_cpu_percent": daemon_cpu, "sim_cpu_percent": sim_cpu,
            "combined_cpu_percent": daemon_cpu + sim_cpu,
            "udp_rx_drops": udp_drops(daemon.pid) - drops,
        }
    finally:
        stop(daemon)
        stop(sim)


def summarize(values):
    return {"min": min(values), "max": max(values), "mean": statistics.fmean(values)}


def main():
    if sys.platform != "linux":
        raise SystemExit("perf-loopback 仅支持 Linux")
    missing = [str(path) for path in (DAEMON, CLI, SIM) if not path.is_file()]
    if missing:
        raise SystemExit("缺少 target/debug 产物（请先构建）：" + ", ".join(missing))
    TMP.mkdir(parents=True, exist_ok=True)
    runs = [measure_once(index) for index in range(1, RUNS + 1)]
    summary = {key: summarize([row[key] for row in runs]) for key in SUMMARY_KEYS}
    cpuinfo = Path("/proc/cpuinfo").read_text().splitlines()
    uname = os.uname()
    env = {
        "git_commit": try_text(["git", "rev-parse", "HEAD"]),
        "git_dirty": bool(try_text(["git", "status", "--short"])),
        "rustc": try_text(["rustc", "--version"]),
        "kernel": f"{uname.sysname} {uname.release} {uname.machine}",
        "cpu_model": next((line.split(":", 1)[1].strip() for line in cpuinfo if line.startswith("model name")), None),
        "logical_cpus": os.cpu_count(),
    }
    report = {
        "environment": env,
        "input": {
            "runs": RUNS, "duration_seconds": DURATION, "warmup_seconds": WARMUP,
            "samples_per_tick": SAMPLES, "sample_bytes": SAMPLE_BYTES,
            "event_period_us": EVENT_US, "recording": False,
        },
        "runs": runs, "summary": summary,
    }
    rendered = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    REPORT.write_text(rendered, encoding="utf-8")
    sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
