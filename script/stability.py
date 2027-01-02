#!/usr/bin/env python3
"""运行 M8-01 的 runtime_e2e soak 并采集进程资源曲线。

脚本只包装已构建的 Rust 测试可执行文件，不编译 Rust。无阈值时输出 pilot
数据且不判定资源门槛；同时提供内存增长与句柄增长阈值时才计算
resource_passed。报告不推算重连次数。
"""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import os
import re
import signal
import subprocess
import sys
import threading
import time
from collections import deque
from pathlib import Path
from typing import Callable, Sequence

SCHEMA_VERSION = 1
ROOT = Path(__file__).resolve().parent.parent
TEST_NAME = "dynamic_udp_session_records_and_reopens_mf4"
START_RE = re.compile(r"^SOAK_START\s+(\d+)$")
DONE_RE = re.compile(r"^SOAK_DONE\s+(\d+)\s+(\d+)$")
MIB = 1024 * 1024


def current_platform() -> str:
    if sys.platform.startswith("linux"):
        return "linux"
    if sys.platform == "win32":
        return "windows"
    raise ValueError(f"不支持的平台: {sys.platform}")


def test_command(test_bin: Path) -> list[str]:
    return [str(test_bin), TEST_NAME, "--exact", "--nocapture"]


def read_linux_metrics(pid: int, proc_root: Path = Path("/proc")) -> dict[str, int | None]:
    """读取 Linux 进程的 VmRSS（字节）与 /proc/<pid>/fd 项数。"""
    rss_bytes = None
    handles = None
    try:
        status = (proc_root / str(pid) / "status").read_text(encoding="utf-8")
        for line in status.splitlines():
            if line.startswith("VmRSS:"):
                rss_bytes = int(line.split()[1]) * 1024
                break
    except (OSError, ValueError, IndexError):
        pass
    try:
        handles = sum(1 for _ in (proc_root / str(pid) / "fd").iterdir())
    except OSError:
        pass
    return {"rss_bytes": rss_bytes, "handles": handles}


class _ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", ctypes.c_uint32),
        ("PageFaultCount", ctypes.c_uint32),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


class _FileTime(ctypes.Structure):
    _fields_ = [("low", ctypes.c_uint32), ("high", ctypes.c_uint32)]


class _ProcessEntry32W(ctypes.Structure):
    _fields_ = [
        ("size", ctypes.c_uint32),
        ("usage", ctypes.c_uint32),
        ("pid", ctypes.c_uint32),
        ("default_heap_id", ctypes.c_size_t),
        ("module_id", ctypes.c_uint32),
        ("threads", ctypes.c_uint32),
        ("parent_pid", ctypes.c_uint32),
        ("priority_class", ctypes.c_int32),
        ("flags", ctypes.c_uint32),
        ("executable", ctypes.c_wchar * 260),
    ]


def _windows_apis():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    kernel32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
    kernel32.OpenProcess.restype = ctypes.c_void_p
    kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel32.CloseHandle.restype = ctypes.c_int
    kernel32.GetProcessHandleCount.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_uint32),
    ]
    kernel32.GetProcessHandleCount.restype = ctypes.c_int
    kernel32.CreateToolhelp32Snapshot.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    kernel32.CreateToolhelp32Snapshot.restype = ctypes.c_void_p
    kernel32.Process32FirstW.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_ProcessEntry32W),
    ]
    kernel32.Process32FirstW.restype = ctypes.c_int
    kernel32.Process32NextW.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_ProcessEntry32W),
    ]
    kernel32.Process32NextW.restype = ctypes.c_int
    kernel32.GetProcessTimes.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_FileTime),
        ctypes.POINTER(_FileTime),
        ctypes.POINTER(_FileTime),
        ctypes.POINTER(_FileTime),
    ]
    kernel32.GetProcessTimes.restype = ctypes.c_int
    kernel32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    kernel32.WaitForSingleObject.restype = ctypes.c_uint32
    psapi.GetProcessMemoryInfo.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_ProcessMemoryCounters),
        ctypes.c_uint32,
    ]
    psapi.GetProcessMemoryInfo.restype = ctypes.c_int
    return kernel32, psapi


def read_windows_metrics(
    pid: int,
    kernel32=None,
    psapi=None,
) -> dict[str, int | None]:
    """用 Win32 WorkingSetSize 与 HandleCount 读取进程资源。"""
    if kernel32 is None or psapi is None:
        if os.name != "nt":
            return {"rss_bytes": None, "handles": None}
        kernel32, psapi = _windows_apis()
    # PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    handle = kernel32.OpenProcess(0x0410, False, pid)
    if not handle:
        return {"rss_bytes": None, "handles": None}
    rss_bytes = None
    handles = None
    try:
        counters = _ProcessMemoryCounters()
        counters.cb = ctypes.sizeof(counters)
        if psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
            rss_bytes = int(counters.WorkingSetSize)
        count = ctypes.c_uint32()
        if kernel32.GetProcessHandleCount(handle, ctypes.byref(count)):
            handles = int(count.value)
    finally:
        kernel32.CloseHandle(handle)
    return {"rss_bytes": rss_bytes, "handles": handles}


def read_linux_process_info(
    pid: int,
    proc_root: Path = Path("/proc"),
) -> dict[str, object] | None:
    """读取 Linux 进程的父 PID、启动时刻与存活状态。"""
    try:
        stat = (proc_root / str(pid) / "stat").read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    end = stat.rfind(")")
    fields = stat[end + 2 :].split() if end >= 0 else []
    if len(fields) < 20:
        raise ValueError(f"无法解析 /proc/{pid}/stat")
    return {
        "pid": pid,
        "ppid": int(fields[1]),
        "start_token": int(fields[19]),
        "alive": fields[0] not in {"Z", "X", "x"},
    }


def read_windows_process_info(
    pid: int,
    kernel32=None,
) -> dict[str, object] | None:
    """用 Toolhelp 父 PID 与创建时间识别 Windows 进程生命周期。"""
    if kernel32 is None:
        if os.name != "nt":
            raise OSError("Windows 进程检查只能在 Windows 运行")
        kernel32, _ = _windows_apis()

    snapshot = kernel32.CreateToolhelp32Snapshot(0x2, 0)
    invalid = ctypes.c_void_p(-1).value
    if not snapshot or snapshot == invalid:
        raise OSError("无法创建 Windows 进程快照")
    try:
        entry = _ProcessEntry32W()
        entry.size = ctypes.sizeof(entry)
        found = False
        present = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while present:
            if entry.pid == pid:
                found = True
                break
            present = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
        if not found:
            return None
        parent_pid = int(entry.parent_pid)
    finally:
        kernel32.CloseHandle(snapshot)

    # QUERY_LIMITED_INFORMATION | SYNCHRONIZE
    handle = kernel32.OpenProcess(0x00101000, False, pid)
    if not handle:
        raise OSError(f"无法打开 Windows 进程 {pid}")
    try:
        created = _FileTime()
        exited = _FileTime()
        kernel_time = _FileTime()
        user_time = _FileTime()
        if not kernel32.GetProcessTimes(
            handle,
            ctypes.byref(created),
            ctypes.byref(exited),
            ctypes.byref(kernel_time),
            ctypes.byref(user_time),
        ):
            raise OSError(f"无法读取 Windows 进程 {pid} 创建时间")
        wait_result = kernel32.WaitForSingleObject(handle, 0)
        if wait_result not in (0, 0x102):
            raise OSError(f"无法确认 Windows 进程 {pid} 生命周期")
        start_token = (int(created.high) << 32) | int(created.low)
        return {
            "pid": pid,
            "ppid": parent_pid,
            "start_token": start_token,
            "alive": wait_result == 0x102,
        }
    finally:
        kernel32.CloseHandle(handle)


def read_process_info(pid: int, platform: str) -> dict[str, object] | None:
    if platform == "linux":
        return read_linux_process_info(pid)
    if platform == "windows":
        return read_windows_process_info(pid)
    raise ValueError(f"不支持的平台: {platform}")


def read_process_metrics(pid: int, platform: str) -> dict[str, int | None]:
    if platform == "linux":
        return read_linux_metrics(pid)
    if platform == "windows":
        return read_windows_metrics(pid)
    raise ValueError(f"不支持的平台: {platform}")


def _snapshot_probe(
    reader: Callable[[int, str], dict[str, int | None]],
    pid: int,
    platform: str,
) -> dict[str, object]:
    try:
        raw = reader(pid, platform)
        rss = raw.get("rss_bytes")
        handles = raw.get("handles")
        return {
            "pid": pid,
            "rss_bytes": rss if isinstance(rss, int) and not isinstance(rss, bool) else None,
            "handles": handles if isinstance(handles, int) and not isinstance(handles, bool) else None,
        }
    except Exception as error:  # 监控失败必须进入报告，不能打断被测进程。
        return {"pid": pid, "rss_bytes": None, "handles": None, "error": str(error)}


def _unavailable_probe(pid: int, reason: str) -> dict[str, object]:
    return {"pid": pid, "rss_bytes": None, "handles": None, "error": reason}


def _child_process_problem(
    info: dict[str, object] | None,
    pid: int,
    parent_pid: int,
) -> str | None:
    if info is None:
        return "进程不存在或已经退出"
    if not isinstance(info, dict):
        return "进程检查结果无效"
    if info.get("pid") != pid:
        return "检查结果的 PID 不一致"
    if info.get("ppid") != parent_pid:
        return f"不是测试进程 {parent_pid} 的子进程"
    token = info.get("start_token")
    if isinstance(token, bool) or not isinstance(token, int):
        return "缺少有效的启动身份"
    if info.get("alive") is not True:
        return "进程不在运行"
    return None


def _same_process_identity(
    info: dict[str, object] | None,
    expected: dict[str, object],
) -> bool:
    return (
        isinstance(info, dict)
        and info.get("pid") == expected.get("pid")
        and info.get("start_token") == expected.get("start_token")
    )


def _metric_summary(
    samples: Sequence[dict[str, object]],
    role: str,
    field: str,
) -> dict[str, int | None]:
    points = [
        sample[role][field]
        for sample in samples
        if isinstance(sample.get(role), dict)
        and isinstance(sample[role].get(field), int)
    ]
    if not points:
        return {"samples": 0, "first": None, "peak": None, "last": None, "growth": None}
    baseline = points[0]
    return {
        "samples": len(points),
        "first": baseline,
        "peak": max(points),
        "last": points[-1],
        "growth": max(0, max(points) - baseline),
    }


def _summarize_resources(samples: Sequence[dict[str, object]]) -> dict[str, object]:
    roles = {}
    for role in ("test", "daemon"):
        roles[role] = {
            "rss_bytes": _metric_summary(samples, role, "rss_bytes"),
            "handles": _metric_summary(samples, role, "handles"),
        }

    def max_growth(field: str) -> int | None:
        if any(roles[role][field]["samples"] < 2 for role in ("test", "daemon")):
            return None
        return max(roles[role][field]["growth"] for role in ("test", "daemon"))

    return {
        **roles,
        "max_rss_growth_bytes": max_growth("rss_bytes"),
        "max_handle_growth": max_growth("handles"),
    }


def _track_output(
    pipe,
    state: dict[str, object],
    lock: threading.Lock,
    stream,
    tail: deque[str],
) -> None:
    try:
        for raw_line in pipe:
            line = raw_line.rstrip("\r\n")
            tail.append(line)
            try:
                stream.write(line + "\n")
                stream.flush()
            except (OSError, ValueError):
                pass
            start = START_RE.fullmatch(line)
            done = DONE_RE.fullmatch(line)
            with lock:
                if line.startswith("SOAK_START"):
                    if not start:
                        state["errors"].append(f"无效 SOAK_START 行: {line}")
                    elif state["daemon_pid"] is not None:
                        state["errors"].append("重复 SOAK_START")
                    else:
                        daemon_pid = int(start.group(1))
                        if daemon_pid <= 0:
                            state["errors"].append("SOAK_START daemon pid 必须为正数")
                        else:
                            state["daemon_pid"] = daemon_pid
                elif line.startswith("SOAK_DONE"):
                    if not done:
                        state["errors"].append(f"无效 SOAK_DONE 行: {line}")
                    elif state["samples"] is not None:
                        state["errors"].append("重复 SOAK_DONE")
                    elif state["daemon_pid"] is None:
                        state["errors"].append("SOAK_DONE 早于 SOAK_START")
                    else:
                        state["samples"] = int(done.group(1))
                        state["duration_ms"] = int(done.group(2))
    except (OSError, UnicodeError, ValueError) as error:
        with lock:
            state["errors"].append(f"读取测试输出失败: {error}")


def _taskkill(pid: int) -> bool:
    try:
        completed = subprocess.run(
            ["taskkill", "/PID", str(pid), "/T", "/F"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=5,
            check=False,
        )
        return completed.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def _process_group_exists(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    except OSError:
        return True
    return True


def _cleanup_processes(process, platform: str) -> None:
    """只清理本脚本创建的测试进程或进程组，不信任 stdout 报告的 PID。"""
    if platform == "windows":
        if process.poll() is None:
            if not _taskkill(process.pid):
                process.kill()
        try:
            process.wait(timeout=5)
        except (subprocess.TimeoutExpired, OSError):
            pass
        return

    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    except OSError:
        if process.poll() is None:
            process.terminate()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        process.poll()  # 及时回收组长，避免僵尸状态掩盖进程组清理结果。
        if not _process_group_exists(process.pid):
            break
        time.sleep(0.05)
    process.poll()
    if _process_group_exists(process.pid):
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except OSError:
            pass
    if process.poll() is None:
        try:
            process.kill()
        except OSError:
            pass
    try:
        process.wait(timeout=5)
    except (subprocess.TimeoutExpired, OSError):
        pass


def _close_output_pipe(process, reader_thread: threading.Thread) -> None:
    reader_thread.join(timeout=2)
    pipe = getattr(process, "stdout", None)
    close = getattr(pipe, "close", None)
    if close is not None:
        try:
            close()
        except (OSError, ValueError):
            pass
    reader_thread.join(timeout=2)


def run_soak(
    test_bin: Path,
    *,
    seconds: int,
    interval: float,
    commit: str,
    output_stream=None,
    timeout: float | None = None,
    max_rss_growth_bytes: float | None = None,
    max_handle_growth: int | None = None,
    platform: str | None = None,
    metric_reader: Callable[[int, str], dict[str, int | None]] | None = None,
    process_info_reader: Callable[[int, str], dict[str, object] | None] | None = None,
    popen: Callable[..., subprocess.Popen] | None = None,
) -> dict[str, object]:
    if isinstance(seconds, bool) or not isinstance(seconds, int) or seconds <= 0:
        raise ValueError("seconds 必须为正整数")
    if not math.isfinite(interval) or interval <= 0:
        raise ValueError("interval 必须为正数")
    if not commit.strip():
        raise ValueError("commit 不能为空")
    if max_rss_growth_bytes is not None and (
        not math.isfinite(max_rss_growth_bytes) or max_rss_growth_bytes < 0
    ):
        raise ValueError("RSS 增长阈值必须为非负数")
    if max_handle_growth is not None and max_handle_growth < 0:
        raise ValueError("句柄增长阈值必须为非负整数")

    platform = platform or current_platform()
    reader = metric_reader or read_process_metrics
    info_reader = process_info_reader or read_process_info
    launcher = popen or subprocess.Popen
    stream = output_stream or sys.stderr
    hard_timeout = timeout if timeout is not None else seconds + 60.0
    if hard_timeout <= 0:
        raise ValueError("timeout 必须为正数")

    binary = Path(test_bin)
    command = test_command(binary)
    environment = os.environ.copy()
    environment["OPENAPE_SOAK_SECONDS"] = str(seconds)
    launched_at = time.monotonic()
    report: dict[str, object] = {
        "schema_version": SCHEMA_VERSION,
        "kind": "stability-soak",
        "commit": commit.strip(),
        "platform": platform,
        "test_bin": str(binary),
        "test_name": TEST_NAME,
        "test_arguments": [TEST_NAME, "--exact", "--nocapture"],
        "seconds": seconds,
        "interval_seconds": interval,
        "elapsed_seconds": 0.0,
        "duration_seconds": 0.0,
        "samples": None,
        "dropped": None,
        "reopened": None,
        "mode": "pilot",
        "resource_evaluated": False,
        "resource_passed": None,
        "thresholds": {
            "max_rss_growth_bytes": max_rss_growth_bytes,
            "max_handle_growth": max_handle_growth,
        },
        "status": "failed",
        "timed_out": False,
        "test_pid": None,
        "daemon_pid": None,
        "daemon_child_verified": False,
        "daemon_identity_consistent": None,
        "daemon_leftover": None,
        "test_exit_code": None,
        "resource_samples": [],
        "resources": _summarize_resources([]),
        "handle_metric": "fd_count" if platform == "linux" else "handle_count",
        "errors": [],
        "warnings": [],
        "output_tail": [],
    }

    if platform not in ("linux", "windows"):
        report["errors"].append(f"不支持的平台: {platform}")
        report["elapsed_seconds"] = round(time.monotonic() - launched_at, 6)
        return report
    if not binary.is_file():
        report["errors"].append(f"测试可执行文件不存在: {binary}")
        report["elapsed_seconds"] = round(time.monotonic() - launched_at, 6)
        return report

    popen_options = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.PIPE,
        "stderr": subprocess.STDOUT,
        "text": True,
        "encoding": "utf-8",
        "errors": "replace",
        "bufsize": 1,
        "cwd": str(ROOT),
        "env": environment,
    }
    if platform == "windows":
        popen_options["creationflags"] = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    else:
        popen_options["start_new_session"] = True
    try:
        process = launcher(command, **popen_options)
    except OSError as error:
        report["errors"].append(f"启动测试失败: {error}")
        report["elapsed_seconds"] = round(time.monotonic() - launched_at, 6)
        return report

    report["test_pid"] = process.pid
    marker_state: dict[str, object] = {
        "daemon_pid": None,
        "samples": None,
        "duration_ms": None,
        "errors": [],
    }
    lock = threading.Lock()
    tail: deque[str] = deque(maxlen=80)
    reader_thread = threading.Thread(
        target=_track_output,
        args=(process.stdout, marker_state, lock, stream, tail),
        name="stability-output",
        daemon=True,
    )
    reader_thread.start()

    resource_samples: list[dict[str, object]] = []
    started_monitoring = None
    next_sample = None
    final_sampled = False
    timed_out = False
    deadline = launched_at + hard_timeout
    daemon_identity: dict[str, object] | None = None
    daemon_child_verified = False
    daemon_rejected = False
    daemon_identity_consistent: bool | None = None
    monitor_error_keys: set[str] = set()

    def add_monitor_error(key: str, message: str) -> None:
        if key in monitor_error_keys:
            return
        monitor_error_keys.add(key)
        with lock:
            marker_state["errors"].append(message)

    def probe_daemon(pid: int, phase: str) -> dict[str, object]:
        nonlocal daemon_identity, daemon_child_verified
        nonlocal daemon_rejected, daemon_identity_consistent
        if daemon_rejected:
            return _unavailable_probe(pid, "进程身份未通过校验")
        try:
            info = info_reader(pid, platform)
        except Exception as error:
            daemon_identity_consistent = False
            daemon_rejected = True
            add_monitor_error(
                "process-info",
                f"无法核验 daemon PID {pid} 的身份: {error}",
            )
            return _unavailable_probe(pid, "无法核验进程身份")

        if not daemon_child_verified:
            problem = _child_process_problem(info, pid, process.pid)
            if problem is not None:
                daemon_identity_consistent = False
                daemon_rejected = True
                add_monitor_error(
                    "daemon-child",
                    f"采样前 daemon PID {pid} 校验失败: {problem}",
                )
                return _unavailable_probe(pid, problem)
            daemon_identity = {
                "pid": info["pid"],
                "start_token": info["start_token"],
            }
            daemon_child_verified = True
            if daemon_identity_consistent is not False:
                daemon_identity_consistent = True
            return _snapshot_probe(reader, pid, platform)

        if info is None:
            if phase != "done":
                daemon_identity_consistent = False
                daemon_rejected = True
                add_monitor_error(
                    "daemon-exited",
                    f"采样前 daemon PID {pid} 已退出",
                )
            return _unavailable_probe(pid, "进程已经退出")
        if (
            not isinstance(info, dict)
            or "start_token" not in info
            or "pid" not in info
        ):
            daemon_identity_consistent = False
            daemon_rejected = True
            add_monitor_error(
                "process-info-invalid",
                f"无法核验 daemon PID {pid} 的生命周期身份",
            )
            return _unavailable_probe(pid, "进程身份数据无效")
        if not _same_process_identity(info, daemon_identity):
            if phase != "done":
                daemon_identity_consistent = False
                daemon_rejected = True
                add_monitor_error(
                    "daemon-reused",
                    f"采样前 daemon PID {pid} 已不再对应最初的子进程",
                )
            return _unavailable_probe(pid, "PID 生命周期不一致")

        problem = _child_process_problem(info, pid, process.pid)
        if problem is not None:
            if phase != "done":
                daemon_identity_consistent = False
                daemon_rejected = True
                add_monitor_error(
                    "daemon-lifecycle",
                    f"采样前 daemon PID {pid} 生命周期异常: {problem}",
                )
            return _unavailable_probe(pid, problem)
        return _snapshot_probe(reader, pid, platform)

    def sample(phase: str) -> None:
        with lock:
            daemon_pid = marker_state["daemon_pid"]
        if daemon_pid is None or started_monitoring is None:
            return
        daemon_probe = probe_daemon(int(daemon_pid), phase)
        resource_samples.append({
            "elapsed_seconds": round(time.monotonic() - started_monitoring, 6),
            "phase": phase,
            "test": _snapshot_probe(reader, process.pid, platform),
            "daemon": daemon_probe,
        })

    try:
        while True:
            now = time.monotonic()
            with lock:
                daemon_pid = marker_state["daemon_pid"]
                done = marker_state["samples"] is not None
            if daemon_pid is not None and started_monitoring is None:
                started_monitoring = now
                sample("start")
                next_sample = now + interval
            if done and not final_sampled:
                sample("done")
                final_sampled = True
            if process.poll() is not None:
                break
            if now >= deadline:
                timed_out = True
                break
            if started_monitoring is not None and not done and now >= next_sample:
                sample("periodic")
                next_sample += interval
                while next_sample <= now:
                    next_sample += interval
            delay = 0.05
            if next_sample is not None and not done:
                delay = min(delay, max(0.001, next_sample - time.monotonic()))
            time.sleep(min(delay, max(0.001, deadline - time.monotonic())))
    except BaseException:
        _cleanup_processes(process, platform)
        _close_output_pipe(process, reader_thread)
        raise
    finally:
        if timed_out:
            _cleanup_processes(process, platform)
        elif process.poll() is None:
            try:
                process.wait(timeout=max(0.1, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                timed_out = True
                _cleanup_processes(process, platform)
        _close_output_pipe(process, reader_thread)

    with lock:
        markers = dict(marker_state)
        marker_errors = list(marker_state["errors"])
    if not timed_out and process.poll() not in (None, 0):
        _cleanup_processes(process, platform)
    if (
        markers["duration_ms"] is not None
        and int(markers["duration_ms"]) < seconds * 1000
    ):
        marker_errors.append(
            f"SOAK_DONE duration_ms={markers['duration_ms']} 短于要求的 {seconds * 1000}"
        )

    daemon_leftover = None
    daemon_pid_value = markers["daemon_pid"]
    if (
        daemon_pid_value is not None
        and daemon_child_verified
        and daemon_identity is not None
    ):
        daemon_pid = int(daemon_pid_value)
        try:
            final_info = info_reader(daemon_pid, platform)
        except Exception as error:
            daemon_identity_consistent = False
            marker_errors.append(f"结束时无法核验 daemon PID {daemon_pid}: {error}")
        else:
            if final_info is None:
                daemon_leftover = False
            elif (
                not isinstance(final_info, dict)
                or "pid" not in final_info
                or "start_token" not in final_info
            ):
                daemon_identity_consistent = False
                marker_errors.append(f"结束时无法核验 daemon PID {daemon_pid} 的身份")
            else:
                daemon_leftover = _same_process_identity(final_info, daemon_identity)
                if daemon_leftover:
                    marker_errors.append(
                        f"结束时仍存在最初的 daemon 子进程 {daemon_pid}"
                    )

    elapsed = time.monotonic() - launched_at
    exit_code = process.poll()
    report["timed_out"] = timed_out
    report["test_exit_code"] = exit_code
    report["daemon_pid"] = markers["daemon_pid"]
    report["daemon_child_verified"] = daemon_child_verified
    report["daemon_identity_consistent"] = daemon_identity_consistent
    report["daemon_leftover"] = daemon_leftover
    report["samples"] = markers["samples"]
    report["errors"].extend(marker_errors)
    report["output_tail"] = list(tail)
    report["elapsed_seconds"] = round(elapsed, 6)
    if markers["duration_ms"] is not None:
        report["duration_seconds"] = round(int(markers["duration_ms"]) / 1000, 6)
    else:
        report["duration_seconds"] = round(elapsed, 6)
    report["resource_samples"] = resource_samples
    report["resources"] = _summarize_resources(resource_samples)

    workload_ok = (
        not timed_out
        and exit_code == 0
        and markers["daemon_pid"] is not None
        and markers["samples"] is not None
        and markers["duration_ms"] is not None
        and not report["errors"]
    )
    both_thresholds = max_rss_growth_bytes is not None and max_handle_growth is not None
    report["mode"] = "threshold" if both_thresholds else "pilot"
    if workload_ok:
        report["dropped"] = 0
        report["reopened"] = True
    if both_thresholds:
        report["resource_evaluated"] = True
        resource_errors = []
        if not workload_ok:
            resource_errors.append("工作负载未通过，资源门槛不予放行")
        else:
            rss_growth = report["resources"]["max_rss_growth_bytes"]
            handle_growth = report["resources"]["max_handle_growth"]
            if rss_growth is None:
                resource_errors.append("测试进程或 daemon 的 RSS 样本不足")
            elif rss_growth > max_rss_growth_bytes:
                resource_errors.append("RSS 增长超过阈值")
            if handle_growth is None:
                resource_errors.append("测试进程或 daemon 的句柄样本不足")
            elif handle_growth > max_handle_growth:
                resource_errors.append("句柄增长超过阈值")
        report["resource_passed"] = not resource_errors
        report["errors"].extend(resource_errors)
    elif not both_thresholds and (
        max_rss_growth_bytes is not None or max_handle_growth is not None
    ):
        report["warnings"].append("必须同时提供 RSS 与句柄增长阈值，本次仅作 pilot")

    if timed_out:
        report["status"] = "timeout"
    elif not workload_ok or report["resource_passed"] is False:
        report["status"] = "failed"
    else:
        report["status"] = "passed"
    return report


def _nonnegative_int(value: str) -> int:
    parsed = int(value)
    if parsed < 0:
        raise argparse.ArgumentTypeError("必须为非负整数")
    return parsed


def _positive_int(value: str) -> int:
    parsed = int(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("必须为正整数")
    return parsed


def _positive_float(value: str) -> float:
    parsed = float(value)
    if not math.isfinite(parsed) or parsed <= 0:
        raise argparse.ArgumentTypeError("必须为正数")
    return parsed


def _nonnegative_float(value: str) -> float:
    parsed = float(value)
    if not math.isfinite(parsed) or parsed < 0:
        raise argparse.ArgumentTypeError("必须为非负数")
    return parsed


def _git_commit() -> str:
    return subprocess.check_output(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"],
        text=True,
        timeout=5,
    ).strip()


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test-bin", type=Path, required=True, help="已构建的 runtime_e2e 测试可执行文件")
    parser.add_argument("--seconds", type=_positive_int, default=10, help="传给 OPENAPE_SOAK_SECONDS 的正整数")
    parser.add_argument("--interval", type=_positive_float, default=1.0, help="资源采样间隔秒数")
    parser.add_argument("--timeout", type=_positive_float, help="总超时秒数，默认 seconds + 60")
    parser.add_argument("--output", type=Path, help="JSON 输出文件；省略时写到标准输出")
    parser.add_argument("--commit", help="报告绑定提交，省略时读取当前 HEAD")
    rss = parser.add_mutually_exclusive_group()
    rss.add_argument(
        "--max-rss-growth-mb",
        "--max-rss-growth",
        dest="max_rss_growth_mb",
        type=_nonnegative_float,
        help="测试进程与 daemon 的最大 RSS 增长阈值（MiB）",
    )
    rss.add_argument("--max-rss-growth-bytes", type=_nonnegative_int, help="最大 RSS 增长阈值（字节）")
    parser.add_argument(
        "--max-handle-growth",
        "--max-handles-growth",
        dest="max_handle_growth",
        type=_nonnegative_int,
        help="测试进程与 daemon 的最大句柄增长阈值",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        platform = current_platform()
        commit = args.commit.strip() if args.commit is not None else _git_commit()
        if not commit:
            raise ValueError("commit 不能为空")
        rss_limit = args.max_rss_growth_bytes
        if args.max_rss_growth_mb is not None:
            rss_limit = args.max_rss_growth_mb * MIB
        report = run_soak(
            args.test_bin,
            seconds=args.seconds,
            interval=args.interval,
            commit=commit,
            timeout=args.timeout,
            max_rss_growth_bytes=rss_limit,
            max_handle_growth=args.max_handle_growth,
            platform=platform,
        )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"错误: {error}", file=sys.stderr)
        return 2

    rendered = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    try:
        if args.output is not None:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(rendered, encoding="utf-8")
        else:
            sys.stdout.write(rendered)
    except OSError as error:
        print(f"错误: 写入报告失败: {error}", file=sys.stderr)
        return 2
    if report["status"] == "timeout":
        return 124
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    raise SystemExit(main())
