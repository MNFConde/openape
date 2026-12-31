#!/usr/bin/env python3
"""M9-03.12 真实链路 UDP 场景：真实 openaped + sim-ecu，原生与脚本交替各 5 轮。

场景沿用 docs/14-performance.md：sim-ecu 每 1 ms 触发一拍、每拍 96 个两字节信号，
daemon 经 UDP 收，录制关闭。每轮预热 2 秒、采样 10 秒；奇数轮跑原生（不挂脚本）、
偶数轮挂脚本，两边的发送/接收/丢失口径分开量。

口径：
* **上游未发齐** = 固定布局每拍帧数 × 采样毫秒数 − sim 自报发送增量 − sim 自报
  丢帧增量（sim 自己发不出去的那些不算内核丢）。固定节拍用 sim 单调时钟，
  从预热后的新快照到首个满采样时长的快照，单独记录实际窗口；
* **内核丢失** = `/proc/<daemon>/net/udp` 的接收队列丢包增量（仅 Linux，内核视角）；
* **脚本新增丢失** = 脚本报告里的 `units_in − units_committed`（进了脚本但没提交）；
* **对账** = 脚本报告的批次号连续（`batches == last_batch`）、`consistent` 为真、
  事件序号缺口为 0、批处理占用时间分布的跨拍比例。

用法：
    python3 script/script_link.py --daemon target/debug/openaped --cli target/debug/openape \\
        --sim target/debug/examples/perf_udp --worker target/release/openape-script-worker \\
        --script fixtures/script-tasks/link-adapter.lua --out tmp/script-link/linux
"""

import argparse
import json
import os
import re
import select
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SAMPLES, SAMPLE_BYTES, SIGNAL_BASE = 96, 2, 0x1000
SAMPLE_ARGS = [
    x
    for i in range(SAMPLES)
    for x in ("--sample", f"0x{SIGNAL_BASE + i * SAMPLE_BYTES:x}:{SAMPLE_BYTES}")
]


def spawn(args, env=None):
    return subprocess.Popen(
        args,
        cwd=ROOT,
        env={**os.environ, "RUST_LOG": "error", **(env or {})},
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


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


class Reader:
    """按字节非阻塞读管道。

    不能用 `select` + `readline`：Python 的文本流会先把管道内容吞进自己的缓冲，
    之后 `select` 说"没数据"而缓冲里还压着一批旧行，读到的 STATS 会停在几秒前
    ——上一版就是这么把"发送帧数"读少了一个数量级的。
    """

    def __init__(self, proc):
        self.proc = proc
        self.fd = proc.stdout.fileno()
        os.set_blocking(self.fd, False)
        self.buffer = b""

    def drain(self):
        while True:
            try:
                chunk = os.read(self.fd, 65536)
            except BlockingIOError:
                return
            if not chunk:
                return
            self.buffer += chunk

    def line(self, timeout=30.0):
        deadline = time.monotonic() + timeout
        while b"\n" not in self.buffer:
            self.drain()
            if b"\n" in self.buffer:
                break
            if time.monotonic() > deadline:
                raise RuntimeError("等待进程输出超时")
            time.sleep(0.01)
        line, self.buffer = self.buffer.split(b"\n", 1)
        return line.decode("utf-8", "replace").strip()

    def fixed_stats(self, baseline=None, duration=0):
        """只用完整行。先丢弃预热快照，终点由时间决定，与收发计数无关。"""
        if baseline is None:
            self.drain()
            partial = self.buffer.rsplit(b"\n", 1)[-1]
            self.buffer = partial
            if partial:
                self.line(5)
        previous = baseline
        deadline = time.monotonic() + 5
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise RuntimeError("等待固定节拍快照超时")
            line = self.line(remaining)
            match = re.fullmatch(r"STATS sent=(\d+) dropped=(\d+) at_us=(\d+)", line)
            if not match:
                raise RuntimeError("需要带 at_us 单调时间的固定节拍 perf_udp 快照")
            current = tuple(map(int, match.groups()))
            if previous is None:
                return current
            if (current[2] <= previous[2] or current[0] < previous[0]
                    or current[1] < previous[1]):
                raise RuntimeError("固定节拍快照时间或计数回退")
            if current[2] - baseline[2] >= duration * 1_000_000:
                return current
            previous = current

    def last_stats(self):
        self.drain()
        matches = re.findall(rb"STATS sent=(\d+) dropped=(\d+)", self.buffer)
        if not matches:
            raise RuntimeError("sim-ecu 没有打出 STATS 行")
        sent, dropped = matches[-1]
        return int(sent), int(dropped)


def udp_drops(pid):
    """daemon 的 UDP 套接字接收队列丢包（仅 Linux 内核视角）。"""
    if sys.platform != "linux":
        return None
    process = Path(f"/proc/{pid}")
    sockets = set()
    try:
        for entry in (process / "fd").iterdir():
            try:
                sockets.add(os.readlink(entry))
            except FileNotFoundError:
                continue
        rows = (process / "net/udp").read_text().splitlines()[1:]
    except (FileNotFoundError, PermissionError):
        return None
    drops = [int(row[-1]) for row in map(str.split, rows) if f"socket:[{row[9]}]" in sockets]
    if len(drops) != 1:
        return None
    return drops[0]


def daemon_metrics(cli, url):
    done = subprocess.run(
        [str(cli), "--json", f"--via-daemon={url}", "metrics"],
        cwd=ROOT, text=True, capture_output=True, timeout=15,
    )
    if done.returncode != 0:
        raise RuntimeError(f"读 daemon 指标失败：{done.stderr.strip()[:200]}")
    return json.loads(done.stdout)


def read_report(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def measure_round(index, args, with_script):
    sim = daemon = None
    sim_reader = None
    report_path = Path(args.out) / f"report-{index}-{'script' if with_script else 'native'}.json"
    try:
        sim = spawn([str(args.sim), "127.0.0.1:0", *(["--fixed-rate"] if args.fixed_rate else [])])
        sim_reader = Reader(sim)
        ready = sim_reader.line(10)
        if not ready.startswith("READY "):
            raise RuntimeError(f"sim-ecu 输出异常：{ready}")
        peer = ready.split(maxsplit=1)[1]
        daemon_args = [
            str(args.daemon), "--listen", "127.0.0.1:0", "--xcp-udp", peer,
            "--state-dir", str(Path(args.out) / "state"), *SAMPLE_ARGS,
        ]
        if with_script:
            daemon_args += [
                "--script", str(args.script),
                "--script-report", str(report_path),
                "--script-worker", str(args.worker),
                "--script-tick-us", str(args.tick_us),
                "--script-lease", args.lease,
            ]
        daemon = spawn(daemon_args)
        daemon_reader = Reader(daemon)
        match = None
        for _ in range(40):
            line = daemon_reader.line(30)
            match = re.search(r"http://127\.0\.0\.1:\d+", line)
            if match:
                break
        if match is None:
            raise RuntimeError("daemon 没有输出监听地址")
        url = match.group(0)
        time.sleep(args.warmup)

        # 预热结束时的基线：sim 计数、内核丢包、daemon 指标/脚本报告。
        if args.fixed_rate:
            baseline = sim_reader.fixed_stats()
            sent0, dropped0, start_us = baseline
        else:
            sent0, dropped0 = sim_reader.last_stats()
        drops0 = udp_drops(daemon.pid)
        frames0 = int(daemon_metrics(args.cli, url)["daq_frames_total"])
        report0 = read_report(report_path) if with_script else None
        elapsed = 0.0
        start = time.monotonic()
        if with_script:
            # 预热期本身用不到，直接开始采样：预热只为了让链路与脚本都热起来。
            time.sleep(args.duration)
            elapsed = time.monotonic() - start
            report1 = read_report(report_path)
        else:
            time.sleep(args.duration)
            elapsed = time.monotonic() - start
            report1 = None
        if not args.fixed_rate:
            sent1, dropped1 = sim_reader.last_stats()
        drops1 = udp_drops(daemon.pid)
        frames1 = int(daemon_metrics(args.cli, url)["daq_frames_total"])

        # 等待下一条 STATS 不能延长 daemon 和脚本的采样窗口。
        sim_elapsed = elapsed
        if args.fixed_rate:
            sent1, dropped1, end_us = sim_reader.fixed_stats(baseline, args.duration)
            sim_elapsed = (end_us - start_us) / 1_000_000
        sent_delta = sent1 - sent0
        sim_dropped = dropped1 - dropped0
        kernel_dropped = None if drops0 is None or drops1 is None else drops1 - drops0
        # 实发速率用于观察调度差异，目标帧数由固定布局独立计算。
        rate = sent_delta / max(sim_elapsed, 1e-6)
        row = {
            "round": index,
            "mode": "script" if with_script else "native",
            "seconds": round(elapsed, 3),
            "sim_sent": sent_delta,
            "sim_dropped": sim_dropped,
            "sim_rate_fps": round(rate, 1),
            "kernel_dropped": kernel_dropped,
        }
        if args.fixed_rate:
            row.update(sim_start_us=start_us, sim_end_us=end_us)
        if with_script:
            if report0 is not None and report1 is not None:
                row["script"] = {
                    "events_seen": report1["events_seen"] - report0["events_seen"],
                    "events_gap": report1["events_gap"] - report0["events_gap"],
                    "batches": report1["batches"] - report0["batches"],
                    "units_in": report1["units_in"] - report0["units_in"],
                    "units_committed": report1["units_committed"] - report0["units_committed"],
                    "counters": {
                        key: report1["counters"][key] - report0["counters"][key]
                        for key in report1["counters"]
                    },
                    "latency": report1["latency"],
                    "cross_tick_ratio": report1["cross_tick_ratio"],
                    "last_batch": report1["last_batch"],
                    "batches_total": report1["batches"],
                    "consistent": report1["consistent"],
                    "intents": report1["intents"],
                }
                row["script"]["script_added_loss"] = (
                    row["script"]["units_in"] - row["script"]["units_committed"]
                )
            else:
                row["script"] = None
        row["daemon_received"] = frames1 - frames0
        return row
    finally:
        stop(daemon)
        stop(sim)


def account_upstream(rows):
    # perf_udp 的 maxDto=8，扣除 PID 后只能放 3 个完整信号。
    per_frame = (8 - 1) // SAMPLE_BYTES
    frames_per_tick = (SAMPLES + per_frame - 1) // per_frame
    for row in rows:
        seconds = row["seconds"]
        if "sim_start_us" in row:
            seconds = (row["sim_end_us"] - row["sim_start_us"]) / 1_000_000
        expected = frames_per_tick * round(seconds * 1000)
        row["frames_per_tick"] = frames_per_tick
        row["upstream_expected"] = round(expected, 1)
        row["upstream_missing"] = round(max(0.0, expected - row["sim_sent"] - row["sim_dropped"]), 1)
    return frames_per_tick


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--daemon", required=True)
    parser.add_argument("--cli", required=True)
    parser.add_argument("--sim", required=True)
    parser.add_argument("--fixed-rate", action="store_true", help="按计划节拍发送，落后最多补 32 拍")
    parser.add_argument("--worker", required=True)
    parser.add_argument("--script", required=True)
    parser.add_argument("--lease", default="")
    parser.add_argument("--out", required=True)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--warmup", type=float, default=2.0)
    parser.add_argument("--duration", type=float, default=10.0)
    parser.add_argument("--tick-us", type=int, default=1000)
    args = parser.parse_args()
    if args.rounds < 1 or args.duration <= 0 or args.tick_us <= 0 or args.warmup < 0:
        parser.error("参数超出有效范围")
    Path(args.out).mkdir(parents=True, exist_ok=True)

    rows = []
    for index in range(args.rounds * 2):
        # 原生与脚本交替：偶数轮原生、奇数轮脚本。
        with_script = index % 2 == 1
        row = measure_round(index // 2 + 1, args, with_script)
        rows.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
    scripted = [row for row in rows if row["mode"] == "script"]
    native = [row for row in rows if row["mode"] == "native"]
    frames_per_tick = account_upstream(rows)
    summary = {
        "frames_per_tick": frames_per_tick,
        "rounds": args.rounds,
        "fixed_rate": args.fixed_rate,
        "native": {
            "sim_sent": [row["sim_sent"] for row in native],
            "sim_dropped": [row["sim_dropped"] for row in native],
            "upstream_expected": [row["upstream_expected"] for row in native],
            "daemon_received": [row["daemon_received"] for row in native],
            "upstream_missing": [row["upstream_missing"] for row in native],
            "kernel_dropped": [row["kernel_dropped"] for row in native],
        },
        "script": {
            "sim_sent": [row["sim_sent"] for row in scripted],
            "sim_dropped": [row["sim_dropped"] for row in scripted],
            "upstream_expected": [row["upstream_expected"] for row in scripted],
            "daemon_events": [row["script"]["events_seen"] if row["script"] else None for row in scripted],
            "daemon_received": [row["daemon_received"] for row in scripted],
            "upstream_missing": [row["upstream_missing"] for row in scripted],
            "kernel_dropped": [row["kernel_dropped"] for row in scripted],
            "script_added_loss": [
                row["script"]["script_added_loss"] if row["script"] else None for row in scripted
            ],
            "events_gap": [row["script"]["events_gap"] if row["script"] else None for row in scripted],
            "p50_us": [row["script"]["latency"]["p50_us"] if row["script"] else None for row in scripted],
            "p99_us": [row["script"]["latency"]["p99_us"] if row["script"] else None for row in scripted],
            "cross_tick_ratio": [
                row["script"]["cross_tick_ratio"] if row["script"] else None for row in scripted
            ],
            "consistent": [row["script"]["consistent"] if row["script"] else None for row in scripted],
        },
    }
    (Path(args.out) / "raw.jsonl").write_text(
        "\n".join(json.dumps(row, ensure_ascii=False) for row in rows) + "\n",
        encoding="utf-8",
    )
    (Path(args.out) / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    losses = summary["script"]["script_added_loss"]
    ok = all(value == 0 for value in losses) and all(summary["script"]["consistent"])
    ok = ok and all(row["sim_sent"] > 0 and row["daemon_received"] > 0 for row in rows)
    ok = ok and all(
        row["script"]["events_seen"] > 0 and row["script"]["units_in"] > 0
        and row["script"]["batches"] > 0 and row["script"]["events_gap"] == 0
        and row["script"]["batches_total"] == row["script"]["last_batch"]
        and row["script"]["counters"]["failed"] == 0
        for row in scripted
    )
    print(f"\n脚本对账通过且新增丢失为零：{ok}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
