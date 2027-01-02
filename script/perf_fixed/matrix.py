"""Fixed-rate UDP tiers for the Windows ETW capture driver."""

from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import socket
import struct
import subprocess
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

import script_link as base

SAMPLES = base.SAMPLES
SAMPLE_BYTES = base.SAMPLE_BYTES
SAMPLE_ARGS = list(base.SAMPLE_ARGS)
PER_FRAME = (8 - 1) // SAMPLE_BYTES
FRAMES_PER_TICK = (SAMPLES + PER_FRAME - 1) // PER_FRAME
EVENT_PERIOD_US = 1000
TIERS = ("collect_only", "subscribe", "script", "record")
SUBSCRIPTION_RPC = "/openape.v1.Adapter/SubscribeVersioned"
SUBSCRIPTION_VERSION = 1
SUBSCRIPTION_CAPABILITY = "dto_stream"
SUBSCRIPTION_REQUEST = b"\x0a\x01\x01\x12\x0adto_stream"
STATS_RE = re.compile(r"STATS sent=(\d+) dropped=(\d+)")
URL_RE = re.compile(r"http://127\.0\.0\.1:\d+")
RECORDER_STAT_KEYS = ("received", "written", "dropped_backpressure", "decode_errors")


def now_iso() -> str:
    return dt.datetime.now().astimezone().isoformat(timespec="seconds")


def stop_process(proc: subprocess.Popen | None, capture_stderr: bool = False) -> str:
    if proc is None:
        return ""
    tail = ""
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    if capture_stderr and proc.stderr is not None:
        try:
            tail = proc.stderr.read()[-4096:]
        except Exception:
            tail = ""
    for pipe in (proc.stdin, proc.stdout, proc.stderr):
        if pipe is None:
            continue
        try:
            pipe.close()
        except Exception:
            pass
    return tail


def wait_for_capture(metrics, cli: Path, url: str, timeout: float = 10.0) -> dict:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = metrics(cli, url)
        if int(last.get("daq_frames_total", 0)) > 0:
            return last
        time.sleep(0.1)
    raise RuntimeError(f"等待 DAQ 出帧超时：{last}")


def wait_report(path: Path, timeout: float = 2.0) -> dict | None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        report = base.read_report(path)
        if report is not None:
            return report
        time.sleep(0.05)
    return base.read_report(path)


def wait_script_ready(path: Path, timeout: float = 5.0) -> dict:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        report = base.read_report(path)
        if report is not None:
            last = report
            if int(report.get("events_seen", 0)) > 0:
                return report
        time.sleep(0.1)
    raise RuntimeError(f"脚本报告未就绪：{last}")


class SimMonitor:
    """读取 perf_udp 的 READY 与周期 STATS，并记录每条 STATS 的到达时刻。"""

    def __init__(self, proc: subprocess.Popen):
        self.proc = proc
        self.cv = threading.Condition()
        self.ready: str | None = None
        self.stats: dict | None = None
        self.seq = 0
        self.error: str | None = None
        self.stderr_tail = ""
        self.closing = False
        self.thread = threading.Thread(target=self._run, name="perf-udp-monitor", daemon=True)
        self.thread.start()

    def _notify(self) -> None:
        with self.cv:
            self.cv.notify_all()

    def _run(self) -> None:
        try:
            for line in self.proc.stdout:
                text = line.strip()
                if text.startswith("READY "):
                    with self.cv:
                        self.ready = text.split(maxsplit=1)[1]
                        self.cv.notify_all()
                    continue
                match = STATS_RE.search(text)
                if match:
                    with self.cv:
                        self.seq += 1
                        self.stats = {
                            "seq": self.seq,
                            "sent": int(match.group(1)),
                            "dropped": int(match.group(2)),
                            "at": time.monotonic(),
                        }
                        self.cv.notify_all()
        except (OSError, ValueError) as exc:
            with self.cv:
                if not self.closing:
                    self.error = f"{type(exc).__name__}: {exc}"
                self.cv.notify_all()
        finally:
            with self.cv:
                if not self.closing and self.error is None:
                    self.error = (
                        "perf_udp 在 READY 前结束" if self.ready is None else "perf_udp 输出结束"
                    )
                self.cv.notify_all()

    def wait_ready(self, timeout: float = 10.0) -> str:
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                if self.ready is not None:
                    return self.ready
                if self.error is not None:
                    raise RuntimeError(f"perf_udp 启动失败：{self.error}")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("等待 perf_udp READY 超时")
                self.cv.wait(min(remaining, 0.5))

    def snapshot(self) -> dict | None:
        with self.cv:
            return dict(self.stats) if self.stats is not None else None

    def wait_next(self, after_seq: int, timeout: float = 2.0) -> dict:
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                if self.stats is not None and self.stats["seq"] > after_seq:
                    return dict(self.stats)
                if self.error is not None:
                    raise RuntimeError(f"perf_udp 计数中断：{self.error}")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("等待新的 perf_udp STATS 超时")
                self.cv.wait(min(remaining, 0.5))

    def wait_at_or_after(self, target: float, after_seq: int, timeout: float = 2.0) -> dict:
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                if (
                    self.stats is not None
                    and self.stats["seq"] > after_seq
                    and self.stats["at"] >= target
                ):
                    return dict(self.stats)
                if self.error is not None:
                    raise RuntimeError(f"perf_udp 计数中断：{self.error}")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("等待采样结束的 perf_udp STATS 超时")
                self.cv.wait(min(remaining, 0.5))

    def close(self) -> None:
        with self.cv:
            self.closing = True
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        if self.proc.stderr is not None and not self.stderr_tail:
            try:
                self.stderr_tail = self.proc.stderr.read()[-4096:]
            except Exception:
                pass
        self.thread.join(timeout=2)
        for pipe in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            if pipe is None:
                continue
            try:
                pipe.close()
            except Exception:
                pass


class RecorderClient:
    """外部 Recorder 客户端：首条样本输出 READY，stdin 一行后结束并输出计数 JSON。"""

    def __init__(self, binary: Path, url: str, output_path: Path):
        self.binary = Path(binary)
        self.url = url
        self.output_path = Path(output_path)
        self.started_at = time.monotonic()
        self.proc = subprocess.Popen(
            [str(self.binary), self.url, str(self.output_path)],
            cwd=ROOT,
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=1,
        )
        self.cv = threading.Condition()
        self.ready = False
        self.ready_at: float | None = None
        self.stdout_lines: list[str] = []
        self.json_lines: list[str] = []
        self.parse_error: str | None = None
        self.stdout_eof = False
        self.stderr_chunks: list[str] = []
        self._stdout_thread = threading.Thread(
            target=self._read_stdout, name="recorder-stdout", daemon=True
        )
        self._stderr_thread = threading.Thread(
            target=self._read_stderr, name="recorder-stderr", daemon=True
        )
        self._stdout_thread.start()
        self._stderr_thread.start()

    @property
    def pid(self) -> int:
        return self.proc.pid

    def _read_stdout(self) -> None:
        try:
            assert self.proc.stdout is not None
            lines = 0
            for line in self.proc.stdout:
                text = line.strip()
                if not text:
                    continue
                with self.cv:
                    if lines < 500:
                        self.stdout_lines.append(text)
                        lines += 1
                    if text == "READY" or text.startswith("READY "):
                        self.ready = True
                        if self.ready_at is None:
                            self.ready_at = time.monotonic()
                    elif text.startswith("{") and text.endswith("}"):
                        self.json_lines.append(text)
                    self.cv.notify_all()
        except (OSError, ValueError) as exc:
            with self.cv:
                self.parse_error = f"stdout 读取异常：{type(exc).__name__}: {exc}"
        finally:
            with self.cv:
                self.stdout_eof = True
                self.cv.notify_all()

    def _read_stderr(self) -> None:
        try:
            assert self.proc.stderr is not None
            for line in self.proc.stderr:
                self.stderr_chunks.append(line)
                if sum(len(chunk) for chunk in self.stderr_chunks) > 16384:
                    self.stderr_chunks = self.stderr_chunks[-64:]
        except (OSError, ValueError):
            pass

    def stderr_tail(self, limit: int = 2048) -> str:
        return "".join(self.stderr_chunks)[-limit:]

    def stdout_tail(self, limit: int = 1024) -> str:
        with self.cv:
            text = "\n".join(self.stdout_lines)
        return text[-limit:]

    def alive(self) -> bool:
        return self.proc.poll() is None

    def _failure(self, message: str) -> str:
        parts = [message]
        code = self.proc.poll()
        if code is not None:
            parts.append(f"exit_code={code}")
        stderr = self.stderr_tail(512).strip()
        if stderr:
            parts.append(f"stderr={stderr!r}")
        stdout = self.stdout_tail(512).strip()
        if stdout:
            parts.append(f"stdout={stdout!r}")
        return "；".join(parts)

    def wait_ready(self, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                if self.ready:
                    return
                if self.parse_error:
                    raise RuntimeError(self._failure(self.parse_error))
                if self.stdout_eof:
                    raise RuntimeError(self._failure("Recorder 在输出 READY 前退出或关闭 stdout"))
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(self._failure("等待 Recorder READY 超时"))
                self.cv.wait(min(remaining, 0.25))

    def _parse_final_stats(self) -> dict:
        if self.parse_error:
            raise RuntimeError(f"Recorder 输出解析失败：{self.parse_error}")
        with self.cv:
            candidates = list(self.json_lines)
        if not candidates:
            raise RuntimeError(self._failure("Recorder 未输出最终计数 JSON"))
        last_error = "无可用 JSON"
        for line in reversed(candidates):
            try:
                obj = json.loads(line)
            except ValueError as exc:
                last_error = f"{type(exc).__name__}: {exc}"
                continue
            if not isinstance(obj, dict):
                last_error = "JSON 顶层不是对象"
                continue
            missing = [key for key in RECORDER_STAT_KEYS if key not in obj]
            if missing:
                last_error = f"缺少字段 {missing}"
                continue
            stats: dict[str, int] = {}
            invalid = None
            for key in RECORDER_STAT_KEYS:
                value = obj[key]
                if isinstance(value, bool) or not isinstance(value, int) or value < 0:
                    invalid = f"字段 {key}={value!r} 不是非负整数"
                    break
                stats[key] = value
            if invalid is None:
                return stats
            last_error = invalid
        raise RuntimeError(self._failure(f"Recorder 最终 JSON 无效：{last_error}"))

    def finish(self, timeout: float = 10.0) -> dict:
        if self.proc.poll() is not None:
            raise RuntimeError(self._failure("Recorder 在发送结束信号前已经退出"))
        if self.proc.stdin is None:
            raise RuntimeError("Recorder stdin 不可用")
        try:
            self.proc.stdin.write("\n")
            self.proc.stdin.flush()
            self.proc.stdin.close()
        except OSError as exc:
            raise RuntimeError(f"向 Recorder 发送结束信号失败：{exc}")
        try:
            returncode = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=5)
            raise TimeoutError(self._failure("Recorder 未在收到结束信号后退出"))
        finished_at = time.monotonic()
        self._stdout_thread.join(timeout=3.0)
        self._stderr_thread.join(timeout=1.0)
        if returncode != 0:
            raise RuntimeError(self._failure(f"Recorder 退出码非零（{returncode}）"))
        if not self.ready:
            raise RuntimeError(self._failure("Recorder 未输出 READY 即结束"))
        stats = self._parse_final_stats()
        return {
            "pid": self.proc.pid,
            "exit_code": returncode,
            "ready": self.ready,
            "ready_at": self.ready_at,
            "started_at": self.started_at,
            "finished_at": finished_at,
            "stats": stats,
            "stderr_tail": self.stderr_tail(),
            "stdout_tail": self.stdout_tail(),
        }

    def diagnostics(self) -> dict:
        self._stderr_thread.join(timeout=0.5)
        self._stdout_thread.join(timeout=0.5)
        return {
            "client": str(self.binary),
            "client_pid": self.proc.pid,
            "endpoint": self.url,
            "output_path": str(self.output_path),
            "ready": self.ready,
            "exit_code": self.proc.poll(),
            "stderr_tail": self.stderr_tail(2048),
            "stdout_tail": self.stdout_tail(1024),
        }

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self._stdout_thread.join(timeout=2.0)
        self._stderr_thread.join(timeout=1.0)
        for pipe in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            if pipe is None:
                continue
            try:
                pipe.close()
            except Exception:
                pass


def _varint(buf: bytearray, index: int, end: int) -> tuple[int | None, int]:
    value = 0
    shift = 0
    while index < end:
        byte = buf[index]
        index += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, index
        shift += 7
        if shift > 63:
            return None, index
    return None, index


def _parse_gap(buf: bytearray, start: int, end: int) -> tuple[str, int]:
    reason = ""
    skipped = 0
    index = start
    while index < end:
        tag, index = _varint(buf, index, end)
        if tag is None:
            break
        field = tag >> 3
        wire = tag & 7
        if wire == 0:
            value, index = _varint(buf, index, end)
            if value is None:
                break
            if field == 2:
                skipped = value
        elif wire == 2:
            length, index = _varint(buf, index, end)
            if length is None:
                break
            item_end = index + length
            if item_end > end:
                break
            if field == 1:
                reason = bytes(buf[index:item_end]).decode("utf-8", "replace")
            index = item_end
        elif wire == 1:
            index += 8
        elif wire == 5:
            index += 4
        else:
            break
    return reason, skipped


def _parse_event(buf: bytearray, start: int, end: int) -> tuple[int, int, bool, str, int]:
    seq = 0
    payload_field = 0
    is_gap = False
    reason = ""
    skipped = 0
    index = start
    while index < end:
        tag, index = _varint(buf, index, end)
        if tag is None:
            break
        field = tag >> 3
        wire = tag & 7
        if wire == 0:
            value, index = _varint(buf, index, end)
            if value is None:
                break
            if field == 12:
                seq = value
        elif wire == 2:
            length, index = _varint(buf, index, end)
            if length is None:
                break
            item_end = index + length
            if item_end > end:
                break
            if field in (16, 17, 18, 19):
                payload_field = field
            if field == 19:
                is_gap = True
                reason, skipped = _parse_gap(buf, index, item_end)
            index = item_end
        elif wire == 1:
            index += 8
        elif wire == 5:
            index += 4
        else:
            break
    return seq, payload_field, is_gap, reason, skipped


class GrpcWebSubscriber:
    """用纯标准库的 HTTP/1.1 + gRPC-Web 读取 Adapter/SubscribeVersioned。"""

    def __init__(self, url: str):
        parsed = urllib.parse.urlparse(url)
        if parsed.scheme != "http" or not parsed.hostname or parsed.port is None:
            raise ValueError(f"不支持的回环 daemon 地址：{url}")
        self.host = parsed.hostname
        self.port = parsed.port
        self.closing = threading.Event()
        self.cv = threading.Condition()
        self.state = {
            "frames_total": 0,
            "events": 0,
            "gap_notices": 0,
            "gap_skipped": 0,
            "payload_bytes": 0,
            "payload_kinds": {},
            "gap_skipped_by_reason": {},
            "first_delivery_seq": None,
            "last_delivery_seq": None,
            "http_status": None,
            "grpc_status": None,
            "grpc_message": "",
            "error": None,
            "ended_early": False,
            "unknown_flags": 0,
        }
        self.sock = socket.create_connection((self.host, self.port), timeout=5.0)
        frame = b"\x00" + struct.pack(">I", len(SUBSCRIPTION_REQUEST)) + SUBSCRIPTION_REQUEST
        headers = (
            f"POST {SUBSCRIPTION_RPC} HTTP/1.1\r\n"
            f"Host: {self.host}:{self.port}\r\n"
            "content-type: application/grpc-web+proto\r\n"
            "x-grpc-web: 1\r\n"
            f"content-length: {len(frame)}\r\n"
            "connection: close\r\n\r\n"
        ).encode("ascii")
        self.sock.sendall(headers + frame)
        self.sock.settimeout(0.2)
        self.thread = threading.Thread(target=self._run, name="grpc-web-subscriber", daemon=True)
        self.thread.start()

    def _publish(self) -> None:
        with self.cv:
            self.cv.notify_all()

    def _run(self) -> None:
        frames_total = 0
        dirty = 0
        notified = False
        events = 0
        gap_notices = 0
        gap_skipped = 0
        payload_bytes = 0
        payload_kinds: dict[str, int] = {}
        gap_skipped_by_reason: dict[str, int] = {}
        first_seq: int | None = None
        last_seq: int | None = None
        http_status: int | None = None
        grpc_status: int | None = None
        grpc_message = ""
        unknown_flags = 0
        error: str | None = None
        ended_early = False
        header_done = False
        chunked = True
        header_buf = bytearray()
        chunk_buf = bytearray()
        grpc_buf = bytearray()
        grpc_pos = 0

        def publish() -> None:
            with self.cv:
                self.state.update(
                    {
                        "frames_total": frames_total,
                        "events": events,
                        "gap_notices": gap_notices,
                        "gap_skipped": gap_skipped,
                        "payload_bytes": payload_bytes,
                        "payload_kinds": dict(payload_kinds),
                        "gap_skipped_by_reason": dict(gap_skipped_by_reason),
                        "first_delivery_seq": first_seq,
                        "last_delivery_seq": last_seq,
                        "http_status": http_status,
                        "grpc_status": grpc_status,
                        "grpc_message": grpc_message,
                        "error": error,
                        "ended_early": ended_early,
                        "unknown_flags": unknown_flags,
                    }
                )
                self.cv.notify_all()

        try:
            while not self.closing.is_set():
                try:
                    data = self.sock.recv(65536)
                except socket.timeout:
                    continue
                except OSError as exc:
                    if not self.closing.is_set():
                        error = f"{type(exc).__name__}: {exc}"
                    break
                if not data:
                    if not self.closing.is_set():
                        ended_early = True
                    break

                if not header_done:
                    header_buf.extend(data)
                    marker = header_buf.find(b"\r\n\r\n")
                    if marker < 0:
                        if len(header_buf) > 1024 * 1024:
                            error = "gRPC-Web 响应头过大"
                            break
                        continue
                    head = bytes(header_buf[:marker])
                    data = bytes(header_buf[marker + 4 :])
                    header_buf.clear()
                    header_done = True
                    status_line = head.split(b"\r\n", 1)[0].decode("latin1", "replace")
                    match = re.match(r"HTTP/\d(?:\.\d)?\s+(\d+)", status_line)
                    http_status = int(match.group(1)) if match else None
                    headers: dict[str, str] = {}
                    for line in head.split(b"\r\n")[1:]:
                        if b":" not in line:
                            continue
                        key, value = line.split(b":", 1)
                        headers[key.strip().lower().decode("latin1")] = value.strip().decode("latin1")
                    chunked = headers.get("transfer-encoding", "").lower() == "chunked"
                    publish()
                    if http_status != 200:
                        error = f"gRPC-Web HTTP 状态 {http_status}: {status_line}"
                        break

                if chunked:
                    chunk_buf.extend(data)
                    finished = False
                    while True:
                        line_end = chunk_buf.find(b"\r\n")
                        if line_end < 0:
                            break
                        size_text = bytes(chunk_buf[:line_end]).split(b";", 1)[0].strip()
                        try:
                            chunk_size = int(size_text, 16)
                        except ValueError:
                            error = f"无法解析 chunk 长度：{size_text!r}"
                            finished = True
                            break
                        if chunk_size == 0:
                            finished = True
                            break
                        needed = line_end + 2 + chunk_size + 2
                        if len(chunk_buf) < needed:
                            break
                        grpc_buf.extend(chunk_buf[line_end + 2 : line_end + 2 + chunk_size])
                        del chunk_buf[:needed]
                    if error is not None:
                        break
                else:
                    grpc_buf.extend(data)
                    finished = False

                blen = len(grpc_buf)
                while grpc_pos + 5 <= blen:
                    flag = grpc_buf[grpc_pos]
                    length = int.from_bytes(grpc_buf[grpc_pos + 1 : grpc_pos + 5], "big")
                    end = grpc_pos + 5 + length
                    if end > blen:
                        break
                    if flag == 0x00:
                        seq, payload_field, is_gap, reason, skipped = _parse_event(
                            grpc_buf, grpc_pos + 5, end
                        )
                        frames_total += 1
                        payload_bytes += length
                        if seq:
                            if first_seq is None:
                                first_seq = seq
                            last_seq = seq
                        if is_gap:
                            gap_notices += 1
                            gap_skipped += skipped
                            key = reason or "(empty)"
                            gap_skipped_by_reason[key] = gap_skipped_by_reason.get(key, 0) + skipped
                        else:
                            events += 1
                            kind = str(payload_field)
                            payload_kinds[kind] = payload_kinds.get(kind, 0) + 1
                    elif flag & 0x80:
                        trailer = bytes(grpc_buf[grpc_pos + 5 : end]).decode("utf-8", "replace")
                        for line in trailer.splitlines():
                            if ":" not in line:
                                continue
                            key, value = line.split(":", 1)
                            key = key.strip().lower()
                            value = value.strip()
                            if key == "grpc-status":
                                try:
                                    grpc_status = int(value)
                                except ValueError:
                                    error = f"非法 grpc-status：{value!r}"
                            elif key == "grpc-message":
                                grpc_message = value
                    else:
                        unknown_flags += 1
                    grpc_pos = end
                    dirty += 1
                if grpc_pos > 1024 * 1024:
                    del grpc_buf[:grpc_pos]
                    grpc_pos = 0
                if dirty >= 64 or (not notified and frames_total):
                    publish()
                    dirty = 0
                    notified = True
                if finished:
                    if not self.closing.is_set():
                        ended_early = True
                    break
        except Exception as exc:
            if not self.closing.is_set():
                error = f"{type(exc).__name__}: {exc}"
        finally:
            if ended_early and grpc_status is None and error is None:
                error = "gRPC-Web 流在采样结束前关闭且未带 grpc-status"
            publish()

    def wait_ready(self, timeout: float = 5.0) -> None:
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                state = self.state
                if state["error"]:
                    raise RuntimeError(f"订阅启动失败：{state['error']}")
                if state["http_status"] is not None and state["http_status"] != 200:
                    raise RuntimeError(f"订阅 HTTP 状态异常：{state['http_status']}")
                if state["grpc_status"] not in (None, 0):
                    raise RuntimeError(
                        f"订阅 gRPC 状态异常：{state['grpc_status']} {state['grpc_message']}"
                    )
                if state["http_status"] == 200 and (
                    state["frames_total"] > 0 or state["grpc_status"] is not None
                ):
                    return
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("等待订阅首帧超时")
                self.cv.wait(min(remaining, 0.5))

    def snapshot(self) -> dict:
        with self.cv:
            out = dict(self.state)
            out["payload_kinds"] = dict(self.state["payload_kinds"])
            out["gap_skipped_by_reason"] = dict(self.state["gap_skipped_by_reason"])
            return out

    def stop(self) -> None:
        self.closing.set()
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass
        self.thread.join(timeout=3)

    def check(self) -> dict:
        state = self.snapshot()
        if state["error"]:
            raise RuntimeError(f"订阅失败：{state['error']}")
        if state["http_status"] != 200:
            raise RuntimeError(f"订阅 HTTP 状态异常：{state['http_status']}")
        if state["grpc_status"] not in (None, 0):
            raise RuntimeError(f"订阅 gRPC 状态异常：{state['grpc_status']} {state['grpc_message']}")
        if state["ended_early"]:
            raise RuntimeError("订阅流在采样结束前关闭")
        return state


def subscription_delta(start: dict, end: dict) -> dict:
    def diff(key: str):
        left = start.get(key)
        right = end.get(key)
        if left is None or right is None:
            return None
        return right - left

    def dict_diff(key: str) -> dict:
        left = start.get(key, {})
        right = end.get(key, {})
        return {
            name: right.get(name, 0) - left.get(name, 0)
            for name in sorted(set(left) | set(right))
            if right.get(name, 0) - left.get(name, 0) != 0
        }

    return {
        "rpc": SUBSCRIPTION_RPC,
        "version": SUBSCRIPTION_VERSION,
        "capability": SUBSCRIPTION_CAPABILITY,
        "http_status": end["http_status"],
        "grpc_status": end["grpc_status"],
        "grpc_message": end["grpc_message"],
        "frames_total": diff("frames_total"),
        "events": diff("events"),
        "gap_notices": diff("gap_notices"),
        "gap_skipped": diff("gap_skipped"),
        "payload_bytes": diff("payload_bytes"),
        "payload_kinds": dict_diff("payload_kinds"),
        "gap_skipped_by_reason": dict_diff("gap_skipped_by_reason"),
        "last_delivery_seq_start": start.get("last_delivery_seq"),
        "last_delivery_seq_end": end.get("last_delivery_seq"),
        "delivery_seq_advance": (
            None
            if start.get("last_delivery_seq") is None or end.get("last_delivery_seq") is None
            else end["last_delivery_seq"] - start["last_delivery_seq"]
        ),
        "unknown_flags": diff("unknown_flags"),
        "ended_early": end["ended_early"],
        "error": end["error"],
    }


def script_delta(start: dict | None, end: dict | None) -> dict | None:
    if start is None or end is None:
        return None

    def diff(key: str) -> int:
        return int(end[key]) - int(start[key])

    counters = {
        key: int(end["counters"][key]) - int(start["counters"].get(key, 0)) for key in end["counters"]
    }
    units_in = diff("units_in")
    units_committed = diff("units_committed")
    return {
        "events_seen": diff("events_seen"),
        "events_gap": diff("events_gap"),
        "batches": diff("batches"),
        "units_in": units_in,
        "units_committed": units_committed,
        "script_added_loss": units_in - units_committed,
        "counters": counters,
        "latency": end["latency"],
        "cross_tick_ratio": end["cross_tick_ratio"],
        "consistent": end["consistent"],
        "last_batch": end["last_batch"],
        "batches_total": end["batches"],
        "intents": end["intents"],
        "report_uptime_ms": end.get("uptime_ms"),
        "seq_first": end.get("seq_first"),
        "seq_last": end.get("seq_last"),
    }


def failed_row(round_index: int, tier: str, exc: Exception) -> dict:
    return {
        "round": round_index,
        "tier": tier,
        "status": "failed",
        "error": f"{type(exc).__name__}: {exc}",
        "sample_seconds": None,
        "window": None,
        "counts": None,
        "resources": None,
        "subscription": None,
        "script": None,
        "recording": None,
        "daemon_metrics": None,
        "run_environment": None,
    }


def wait_daemon_url(daemon: subprocess.Popen, reader: base.Reader, timeout: float = 30.0) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if daemon.poll() is not None:
            tail = ""
            if daemon.stderr is not None:
                try:
                    tail = daemon.stderr.read()[-2048:]
                except Exception:
                    pass
            raise RuntimeError(f"daemon 提前退出（{daemon.returncode}）：{tail.strip()}")
        try:
            line = reader.line(timeout=min(2.0, max(0.1, deadline - time.monotonic())))
        except RuntimeError:
            continue
        match = URL_RE.search(line)
        if match:
            return match.group(0)
    raise TimeoutError("等待 daemon 监听地址超时")


def measure_tier(
    tier: str,
    round_index: int,
    args: argparse.Namespace,
    report_root: Path,
    runtime,
) -> dict:
    report_path = report_root / f"round-{round_index}-script.json"
    if tier == "script":
        report_path.unlink(missing_ok=True)
        report_path.with_suffix(".tmp").unlink(missing_ok=True)
    recordings_dir = args.out / "recordings"
    mf4_path = recordings_dir / f"round-{round_index}-record.mf4"
    if tier == "record":
        recordings_dir.mkdir(parents=True, exist_ok=True)
        mf4_path.unlink(missing_ok=True)

    sim = None
    daemon = None
    sim_monitor: SimMonitor | None = None
    subscriber: GrpcWebSubscriber | None = None
    recorder: RecorderClient | None = None
    recorder_result: dict | None = None
    state_td = tempfile.TemporaryDirectory(dir=args.out, prefix=".state-")

    try:
        with state_td as state_dir:
            try:
                sim_args = [str(args.sim), "127.0.0.1:0"]
                if args.fixed_rate:
                    sim_args.append("--fixed-rate")
                sim = runtime.spawn("sim", sim_args)
                sim_monitor = SimMonitor(sim)
                peer = sim_monitor.wait_ready(10.0)

                daemon_args = [
                    str(args.daemon),
                    "--listen",
                    "127.0.0.1:0",
                    "--xcp-udp",
                    peer,
                    "--state-dir",
                    state_dir,
                    *SAMPLE_ARGS,
                ]
                if tier == "script":
                    daemon_args += [
                        "--script",
                        str(args.script),
                        "--script-report",
                        str(report_path),
                        "--script-worker",
                        str(args.worker),
                        "--script-tick-us",
                        str(args.tick_us),
                    ]
                    if args.lease:
                        daemon_args += ["--script-lease", args.lease]
                daemon = runtime.spawn("daemon", daemon_args)
                daemon_reader = base.Reader(daemon)
                url = wait_daemon_url(daemon, daemon_reader)

                if tier == "subscribe":
                    subscriber = GrpcWebSubscriber(url)
                    subscriber.wait_ready(5.0)
                if tier == "record":
                    recorder = RecorderClient(args.recorder, url, mf4_path)
                    runtime.bind(recorder.pid, "recorder")

                capture_wait_started = time.monotonic()
                runtime.wait_pinned(args.cli, url, 10.0)
                startup_wait = time.monotonic() - capture_wait_started
                if args.warmup > 0:
                    time.sleep(args.warmup)

                if tier == "script":
                    wait_script_ready(report_path, 5.0)
                if subscriber is not None:
                    warm = subscriber.snapshot()
                    if warm["frames_total"] <= 0:
                        raise RuntimeError("订阅预热后未收到事件")
                if recorder is not None:
                    recorder.wait_ready(5.0)

                current = sim_monitor.snapshot()
                previous_seq = current["seq"] if current else 0
                sim0 = sim_monitor.wait_next(previous_seq, 2.0)
                window_start = sim0["at"]
                target = window_start + args.duration
                start_iso = now_iso()

                metrics0 = runtime.metrics(args.cli, url)
                metrics0_at = time.monotonic()
                kernel0 = base.udp_drops(daemon.pid)
                recorder_pid = recorder.pid if recorder is not None else None
                cpu0 = runtime.sample(daemon.pid, sim.pid, tier == "script", recorder_pid)
                cpu0_at = time.monotonic()
                client0 = time.process_time()
                sub0 = subscriber.snapshot() if subscriber is not None else None
                script0 = wait_report(report_path, 2.0) if tier == "script" else None
                if tier == "script" and script0 is None:
                    raise RuntimeError("采样前未读到脚本报告")
                load0 = None

                remaining = target - time.monotonic()
                if remaining > 0:
                    time.sleep(remaining)
                sim1 = sim_monitor.wait_at_or_after(target, sim0["seq"], 2.0)

                cpu1 = runtime.sample(daemon.pid, sim.pid, tier == "script", recorder_pid)
                cpu1_at = time.monotonic()
                client1 = time.process_time()
                window_end = sim1["at"]

                sim_monitor.close()
                sim_stopped_at = time.monotonic()
                time.sleep(args.settle)

                metrics1 = runtime.metrics(args.cli, url)
                metrics1_at = time.monotonic()
                kernel1 = base.udp_drops(daemon.pid)
                if subscriber is not None:
                    subscriber.stop()
                    sub1 = subscriber.check()
                else:
                    sub1 = None
                if recorder is not None:
                    recorder_result = recorder.finish(10.0)
                script1 = wait_report(report_path, 2.0) if tier == "script" else None
                if tier == "script" and script1 is None:
                    raise RuntimeError("采样结束未读到脚本报告")
                load1 = None
            finally:
                if subscriber is not None:
                    subscriber.stop()
                if recorder is not None:
                    recorder.stop()
                if sim_monitor is not None:
                    sim_monitor.close()
                elif sim is not None:
                    stop_process(sim)
                if daemon is not None:
                    stop_process(daemon)

        sample_seconds = window_end - window_start
        if sample_seconds <= 0:
            raise RuntimeError("采样窗口非正")
        cpu_window_seconds = cpu1_at - cpu0_at
        snapshot_span_seconds = metrics1_at - metrics0_at
        settle_seconds = metrics1_at - sim_stopped_at

        sim_sent = int(sim1["sent"]) - int(sim0["sent"])
        sim_dropped = int(sim1["dropped"]) - int(sim0["dropped"])
        daemon_received = int(metrics1["daq_frames_total"]) - int(metrics0["daq_frames_total"])
        daemon_dropped = int(metrics1["dropped_frames_total"]) - int(metrics0["dropped_frames_total"])
        kernel_dropped = None if kernel0 is None or kernel1 is None else int(kernel1) - int(kernel0)
        planned_frames = FRAMES_PER_TICK * (sample_seconds * 1_000_000.0 / EVENT_PERIOD_US)
        under_plan = max(0.0, planned_frames - sim_sent - sim_dropped)

        def delta(left, right):
            if left is None or right is None:
                return None
            return right - left

        def percent(seconds, window):
            if seconds is None or window <= 0:
                return None
            return round(seconds / window * 100.0, 3)

        daemon_cpu_s = delta(cpu0["daemon"], cpu1["daemon"])
        sim_cpu_s = delta(cpu0["sim"], cpu1["sim"])
        worker_cpu_s = delta(cpu0["workers"], cpu1["workers"])
        recorder_cpu_s = delta(cpu0["recorder"], cpu1["recorder"])
        client_cpu_s = client1 - client0
        server_parts = [value for value in (daemon_cpu_s, sim_cpu_s, worker_cpu_s) if value is not None]
        server_cpu_s = sum(server_parts) if server_parts else None
        if server_cpu_s is None or (tier == "record" and recorder_cpu_s is None):
            total_cpu_s = None
        else:
            total_cpu_s = (
                server_cpu_s + client_cpu_s + (recorder_cpu_s if recorder_cpu_s is not None else 0.0)
            )

        rss_start = int(metrics0.get("rss_bytes", 0))
        rss_end = int(metrics1.get("rss_bytes", 0))
        counts = {
            "sim_sent": sim_sent,
            "sim_dropped": sim_dropped,
            "sim_rate_fps": round(sim_sent / sample_seconds, 3),
            "daemon_received": daemon_received,
            "daemon_rate_fps": round(daemon_received / sample_seconds, 3),
            "daemon_dropped_frames": daemon_dropped,
            "kernel_udp_dropped": kernel_dropped,
            "planned_frames_1ms": round(planned_frames, 1),
            "under_1ms_plan_frames": round(under_plan, 1),
        }
        resources = {
            "daemon_cpu_seconds": (None if daemon_cpu_s is None else round(daemon_cpu_s, 6)),
            "daemon_cpu_percent": percent(daemon_cpu_s, cpu_window_seconds),
            "sim_cpu_seconds": None if sim_cpu_s is None else round(sim_cpu_s, 6),
            "sim_cpu_percent": percent(sim_cpu_s, cpu_window_seconds),
            "worker_cpu_seconds": (None if worker_cpu_s is None else round(worker_cpu_s, 6)),
            "worker_cpu_percent": percent(worker_cpu_s, cpu_window_seconds),
            "worker_pids": sorted(set(cpu1["worker_pids"]) | set(cpu0["worker_pids"])),
            "recorder_cpu_seconds": (None if recorder_cpu_s is None else round(recorder_cpu_s, 6)),
            "recorder_cpu_percent": percent(recorder_cpu_s, cpu_window_seconds),
            "client_cpu_seconds": round(client_cpu_s, 6),
            "client_cpu_percent": percent(client_cpu_s, cpu_window_seconds),
            "server_cpu_seconds": (None if server_cpu_s is None else round(server_cpu_s, 6)),
            "server_cpu_percent": percent(server_cpu_s, cpu_window_seconds),
            "total_cpu_seconds": (None if total_cpu_s is None else round(total_cpu_s, 6)),
            "total_cpu_percent": percent(total_cpu_s, cpu_window_seconds),
            "daemon_rss_start_bytes": rss_start,
            "daemon_rss_end_bytes": rss_end,
            "daemon_rss_delta_bytes": rss_end - rss_start,
            "daemon_queue_depth_start": int(metrics0.get("queue_depth", 0)),
            "daemon_queue_depth_end": int(metrics1.get("queue_depth", 0)),
        }
        recording = None
        if tier == "record":
            if recorder is None or recorder_result is None:
                raise RuntimeError("录制档未得到外部 Recorder 最终结果")
            mf4_stat = mf4_path.stat() if mf4_path.is_file() else None
            if mf4_stat is None or mf4_stat.st_size <= 0:
                raise RuntimeError(f"Recorder 已结束但 MF4 输出缺失或为空：{mf4_path}")
            recording = {
                "status": "ok",
                "client": str(args.recorder),
                "client_pid": recorder_result["pid"],
                "endpoint": url,
                "output_path": str(mf4_path),
                "output_exists": True,
                "output_size_bytes": mf4_stat.st_size,
                "ready": recorder_result["ready"],
                "exit_code": recorder_result["exit_code"],
                "stats": recorder_result["stats"],
                "counts_scope": "cumulative_since_recorder_start",
                "client_started_before_window_seconds": round(
                    window_start - recorder_result["started_at"], 3
                ),
                "ready_before_window_seconds": (
                    None
                    if recorder_result["ready_at"] is None
                    else round(window_start - recorder_result["ready_at"], 3)
                ),
                "client_runtime_seconds": round(
                    recorder_result["finished_at"] - recorder_result["started_at"],
                    3,
                ),
                "stderr_tail": recorder_result["stderr_tail"],
            }
        row = {
            "round": round_index,
            "tier": tier,
            "status": "ok",
            "sample_seconds": round(sample_seconds, 3),
            "window": {
                "warmup_seconds": args.warmup,
                "requested_duration_seconds": args.duration,
                "startup_wait_seconds": round(startup_wait, 3),
                "sample_seconds": round(sample_seconds, 3),
                "sim_stats_span_seconds": round(sim1["at"] - sim0["at"], 3),
                "cpu_window_seconds": round(cpu_window_seconds, 3),
                "snapshot_span_seconds": round(snapshot_span_seconds, 3),
                "settle_seconds": round(settle_seconds, 3),
                "started_at": start_iso,
            },
            "counts": counts,
            "resources": resources,
            "subscription": (
                subscription_delta(sub0, sub1)
                if subscriber is not None and sub0 is not None and sub1 is not None
                else None
            ),
            "script": (script_delta(script0, script1) if tier == "script" else None),
            "recording": recording,
            "daemon_metrics": {"start": metrics0, "end": metrics1},
            "run_environment": {"loadavg_start": load0, "loadavg_end": load1},
        }
        if tier == "script":
            row["script_report"] = str(report_path)
        return row
    except Exception as exc:
        row = failed_row(round_index, tier, exc)
        if recorder is not None:
            diagnostics = recorder.diagnostics()
            diagnostics.update(
                {
                    "status": "failed",
                    "reason": str(exc),
                    "output_exists": mf4_path.is_file(),
                    "output_size_bytes": (mf4_path.stat().st_size if mf4_path.is_file() else None),
                }
            )
            if recorder_result is not None:
                diagnostics["exit_code"] = recorder_result["exit_code"]
                diagnostics["stats"] = recorder_result["stats"]
                diagnostics["counts_scope"] = "cumulative_since_recorder_start"
            row["recording"] = diagnostics
        return row
