#!/usr/bin/env python3
"""跨 Windows/WSL 诊断子进程监护。

Linux 使用独立会话，Windows 使用带 KILL_ON_JOB_CLOSE 的 Job Object。
报告只包含实际观测结果，采样 IPv4 TCP 回环监听，释放由调用方复核；``guard_passed`` 只表示监护与
收尾通过，命令退出状态仍看 ``returncode``。
"""

from __future__ import annotations

import ctypes
import json
import math
import os
from pathlib import Path
import signal
import socket
import threading
import subprocess
import sys
import time
from typing import Mapping

import stability


SCHEMA_VERSION = 1
LINUX_PROC = Path("/proc")
POLL_INTERVAL_SECONDS = 0.05
NORMAL_SETTLE_SECONDS = 0.2
TERM_GRACE_SECONDS = 1.0
FINAL_WAIT_SECONDS = 5.0
_FORCE_SIGNAL = getattr(signal, "SIGKILL", signal.SIGTERM)

_WRAPPER_CODE = (
    "import json,subprocess,sys\n"
    "command=json.loads(sys.argv[1])\n"
    "if len(sys.stdin.buffer.read(1)) != 1:\n"
    "    raise SystemExit(125)\n"
    "child=subprocess.Popen(command,stdin=subprocess.DEVNULL)\n"
    "raise SystemExit(child.wait())\n"
)

_JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000
_JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION = 1
_JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9


class _JobIoCounters(ctypes.Structure):
    _fields_ = [
        ("ReadOperationCount", ctypes.c_uint64),
        ("WriteOperationCount", ctypes.c_uint64),
        ("OtherOperationCount", ctypes.c_uint64),
        ("ReadTransferCount", ctypes.c_uint64),
        ("WriteTransferCount", ctypes.c_uint64),
        ("OtherTransferCount", ctypes.c_uint64),
    ]


class _JobBasicLimitInformation(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_int64),
        ("PerJobUserTimeLimit", ctypes.c_int64),
        ("LimitFlags", ctypes.c_uint32),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", ctypes.c_uint32),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", ctypes.c_uint32),
        ("SchedulingClass", ctypes.c_uint32),
    ]


class _JobExtendedLimitInformation(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", _JobBasicLimitInformation),
        ("IoInfo", _JobIoCounters),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


class _JobBasicAccountingInformation(ctypes.Structure):
    _fields_ = [
        ("TotalUserTime", ctypes.c_int64),
        ("TotalKernelTime", ctypes.c_int64),
        ("ThisPeriodTotalUserTime", ctypes.c_int64),
        ("ThisPeriodTotalKernelTime", ctypes.c_int64),
        ("TotalPageFaultCount", ctypes.c_uint32),
        ("TotalProcesses", ctypes.c_uint32),
        ("ActiveProcesses", ctypes.c_uint32),
        ("TotalTerminatedProcesses", ctypes.c_uint32),
    ]


def _validated_command(command: list[str]) -> list[str]:
    if not isinstance(command, (list, tuple)) or not command:
        raise ValueError("command 必须是非空字符串列表")
    args = list(command)
    if not isinstance(args[0], str) or not args[0]:
        raise ValueError("command 的可执行文件不能为空")
    if any(not isinstance(part, str) or "\0" in part for part in args):
        raise ValueError("command 的参数必须是不含 NUL 的字符串")
    return args


def _validated_timeout(timeout: float) -> float:
    if isinstance(timeout, bool) or not isinstance(timeout, (int, float)):
        raise ValueError("timeout 必须是正数")
    value = float(timeout)
    if not math.isfinite(value) or value <= 0:
        raise ValueError("timeout 必须是有限正数")
    return value


def _validated_cwd(cwd) -> str | None:
    if cwd is None:
        return None
    value = os.fspath(cwd)
    if not isinstance(value, str):
        raise ValueError("cwd 必须是文本路径或 None")
    return value


def _validated_env(env: Mapping[str, str] | None) -> dict[str, str] | None:
    if env is None:
        return None
    if not isinstance(env, Mapping):
        raise ValueError("env 必须是映射或 None")
    result = dict(env)
    if any(
        not isinstance(key, str)
        or not isinstance(value, str)
        or "\0" in key
        or "\0" in value
        for key, value in result.items()
    ):
        raise ValueError("env 的键和值必须是不含 NUL 的字符串")
    return result


def _decode(value: str | bytes | None) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return value


def _note_error(errors: list[str], error: object) -> None:
    message = str(error)
    if message not in errors:
        errors.append(message)


def _parse_linux_stat(pid: int, text: str) -> dict[str, object]:
    end = text.rfind(")")
    if end < 0:
        raise ValueError(f"无法解析 /proc/{pid}/stat")
    fields = text[end + 2 :].split()
    if len(fields) < 20:
        raise ValueError(f"无法解析 /proc/{pid}/stat")
    return {
        "pid": pid,
        "pgid": int(fields[2]),
        "sid": int(fields[3]),
        "start_token": int(fields[19]),
        "alive": fields[0] not in {"Z", "X", "x"},
    }


def _read_linux_row(
    pid: int,
    proc_root: Path = LINUX_PROC,
) -> dict[str, object] | None:
    try:
        raw = (Path(proc_root) / str(pid) / "stat").read_bytes()
    except OSError:
        return None
    try:
        return _parse_linux_stat(pid, raw.decode("utf-8", errors="replace"))
    except (IndexError, ValueError):
        return None


def _select_linux_session(
    rows: list[dict[str, object]],
    session_id: int,
) -> dict[int, dict[str, object]]:
    selected: dict[int, dict[str, object]] = {}
    for row in rows:
        if row.get("alive") is not True:
            continue
        pid = int(row["pid"])
        if int(row["sid"]) == session_id or int(row["pgid"]) == session_id:
            selected[pid] = row
    return selected


def _read_linux_session(session_id: int) -> dict[int, dict[str, object]]:
    rows: list[dict[str, object]] = []
    with os.scandir(LINUX_PROC) as entries:
        for entry in entries:
            if not entry.name.isdigit():
                continue
            row = _read_linux_row(int(entry.name))
            if row is not None:
                rows.append(row)
    return _select_linux_session(rows, session_id)


def _scan_linux_session(
    session_id: int,
) -> tuple[dict[int, dict[str, object]] | None, str | None]:
    try:
        return _read_linux_session(session_id), None
    except OSError as error:
        return None, str(error)


def _signal_linux_row(row: dict[str, object], signal_number: int) -> bool:
    pid = int(row["pid"])
    expected = int(row["start_token"])
    current = _read_linux_row(pid)
    if (
        current is None
        or current.get("alive") is not True
        or int(current["start_token"]) != expected
    ):
        return False
    try:
        os.kill(pid, signal_number)
    except OSError:
        return False
    return True


def _cleanup_linux_session(
    process: subprocess.Popen,
    session_id: int,
) -> tuple[set[int], list[dict[str, object]], list[str]]:
    observed: set[int] = set()
    errors: list[str] = []

    def snapshot() -> dict[int, dict[str, object]]:
        rows, error = _scan_linux_session(session_id)
        if error is not None:
            _note_error(errors, error)
            return {}
        assert rows is not None
        observed.update(pid for pid in rows if pid != process.pid)
        return rows

    rows = snapshot()
    deadline = time.monotonic() + TERM_GRACE_SECONDS
    while True:
        if process.poll() is not None and not rows:
            return observed, [], errors
        for row in rows.values():
            _signal_linux_row(row, signal.SIGTERM)
        if process.poll() is None and not rows:
            try:
                process.terminate()
            except OSError:
                pass
        if time.monotonic() >= deadline:
            break
        time.sleep(POLL_INTERVAL_SECONDS)
        rows = snapshot()

    deadline = time.monotonic() + FINAL_WAIT_SECONDS
    while True:
        for row in rows.values():
            _signal_linux_row(row, _FORCE_SIGNAL)
        if process.poll() is None and not rows:
            try:
                process.kill()
            except OSError:
                pass
        if process.poll() is not None and not rows:
            return observed, [], errors
        if time.monotonic() >= deadline:
            return observed, list(rows.values()), errors
        time.sleep(POLL_INTERVAL_SECONDS)
        rows = snapshot()


def _close_stdin(process: subprocess.Popen) -> None:
    stream = process.stdin
    process.stdin = None
    if stream is not None:
        try:
            stream.close()
        except (OSError, ValueError):
            pass


def _close_pipes(process: subprocess.Popen) -> None:
    for stream in (process.stdout, process.stderr):
        if stream is not None:
            try:
                stream.close()
            except (OSError, ValueError):
                pass


def _open_pidfd(pid: int) -> int | None:
    open_pidfd = getattr(os, "pidfd_open", None)
    if open_pidfd is None:
        return None
    try:
        return int(open_pidfd(pid))
    except OSError:
        return None


def _close_fd(fd: int | None) -> None:
    if fd is not None:
        try:
            os.close(fd)
        except OSError:
            pass


def _finish_communication(process: subprocess.Popen) -> str:
    try:
        output, _ = process.communicate(timeout=FINAL_WAIT_SECONDS)
        return _decode(output)
    except subprocess.TimeoutExpired as error:
        _close_pipes(process)
        return _decode(error.output)
    except (OSError, ValueError):
        _close_pipes(process)
        return ""


def _windows_kernel32():
    kernel32, _ = stability._windows_apis()
    kernel32.CreateJobObjectW.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p]
    kernel32.CreateJobObjectW.restype = ctypes.c_void_p
    kernel32.SetInformationJobObject.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.c_uint32,
    ]
    kernel32.SetInformationJobObject.restype = ctypes.c_int
    kernel32.AssignProcessToJobObject.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    kernel32.AssignProcessToJobObject.restype = ctypes.c_int
    kernel32.QueryInformationJobObject.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_uint32),
    ]
    kernel32.QueryInformationJobObject.restype = ctypes.c_int
    kernel32.TerminateJobObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    kernel32.TerminateJobObject.restype = ctypes.c_int
    return kernel32


def _windows_error(operation: str) -> OSError:
    get_error = getattr(ctypes, "get_last_error", None)
    code = get_error() if get_error is not None else 0
    return OSError(code, operation) if code else OSError(operation)


class _WindowsJob:
    def __init__(self, api=None) -> None:
        self.api = api or _windows_kernel32()
        self.handle = self.api.CreateJobObjectW(None, None)
        if not self.handle:
            raise _windows_error("CreateJobObjectW 失败")
        info = _JobExtendedLimitInformation()
        info.BasicLimitInformation.LimitFlags = _JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not self.api.SetInformationJobObject(
            self.handle,
            _JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            ctypes.byref(info),
            ctypes.sizeof(info),
        ):
            error = _windows_error("SetInformationJobObject 失败")
            self.close()
            raise error

    def assign(self, process_handle: int) -> None:
        if not self.api.AssignProcessToJobObject(self.handle, int(process_handle)):
            raise _windows_error("AssignProcessToJobObject 失败")

    def query(self) -> tuple[int, int]:
        info = _JobBasicAccountingInformation()
        if not self.api.QueryInformationJobObject(
            self.handle,
            _JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
            ctypes.byref(info),
            ctypes.sizeof(info),
            None,
        ):
            raise _windows_error("QueryInformationJobObject 失败")
        return int(info.ActiveProcesses), int(info.TotalProcesses)

    def terminate(self) -> bool:
        if not self.handle:
            return False
        return bool(self.api.TerminateJobObject(self.handle, 1))

    def close(self) -> None:
        handle = self.handle
        self.handle = None
        if handle:
            self.api.CloseHandle(handle)

    def __enter__(self) -> "_WindowsJob":
        return self

    def __exit__(self, _exc_type, _exc, _traceback) -> None:
        self.close()


def _wait_windows_job(
    job: _WindowsJob,
    wait_seconds: float,
) -> tuple[int | None, int | None, str | None]:
    deadline = time.monotonic() + wait_seconds
    while True:
        try:
            active, total = job.query()
        except OSError as error:
            return None, None, str(error)
        if active == 0 or time.monotonic() >= deadline:
            return active, total, None
        time.sleep(POLL_INTERVAL_SECONDS)


def _linux_listeners(session_id):
    """只认隔离会话当前持有的 IPv4 TCP 监听 socket，避免探测无关服务。"""
    inodes = set()
    for pid in _read_linux_session(session_id):
        try:
            with os.scandir(LINUX_PROC / str(pid) / "fd") as entries:
                for entry in entries:
                    try:
                        target = os.readlink(entry.path)
                    except (FileNotFoundError, ProcessLookupError):
                        continue
                    if target.startswith("socket:["):
                        inodes.add(target[8:-1])
        except (FileNotFoundError, ProcessLookupError):
            continue
    if not inodes:
        return set()
    ports = set()
    for line in (LINUX_PROC / "net/tcp").read_text().splitlines()[1:]:
        fields = line.split()
        if fields[3] == "0A" and fields[9] in inodes:
            address, port = fields[1].split(":")
            if int(address, 16) != int.from_bytes(socket.inet_aton("127.0.0.1"), sys.byteorder):
                raise ValueError("诊断服务监听地址越出本机回环")
            ports.add(int(port, 16))
    return ports


def _windows_listeners(job):
    # JobObjectBasicProcessIdList 的头部为两个 DWORD，后接 ULONG_PTR 数组。
    for capacity in (32, 256, 4096):
        buffer = ctypes.create_string_buffer(8 + capacity * ctypes.sizeof(ctypes.c_size_t))
        if job.api.QueryInformationJobObject(job.handle, 3, buffer, len(buffer), None):
            count = ctypes.c_uint32.from_buffer(buffer, 4).value
            pids = set((ctypes.c_size_t * count).from_buffer(buffer, 8))
            break
        if ctypes.get_last_error() != 234:  # ERROR_MORE_DATA
            raise _windows_error("查询诊断 Job 进程列表失败")
    else:
        raise OSError("诊断 Job 进程列表过大")
    if not pids:
        return set()
    # TCP_TABLE_OWNER_PID_LISTENER = 3，MIB_TCPROW_OWNER_PID 含六个 DWORD。
    table = ctypes.WinDLL("iphlpapi").GetExtendedTcpTable
    size = ctypes.c_uint32(4096)
    for _ in range(5):
        buffer = ctypes.create_string_buffer(size.value)
        code = table(buffer, ctypes.byref(size), False, socket.AF_INET, 3, 0)
        if code == 0:
            count = ctypes.c_uint32.from_buffer(buffer).value
            rows = ((ctypes.c_uint32 * 6) * count).from_buffer(buffer, 4)
            ports = set()
            for _, address, port, _, _, pid in rows:
                if pid in pids:
                    if address != int.from_bytes(socket.inet_aton("127.0.0.1"), "little"):
                        raise ValueError("诊断服务监听地址越出本机回环")
                    ports.add(socket.ntohs(port & 0xffff))
            return ports
        if code != 122:  # ERROR_INSUFFICIENT_BUFFER
            raise OSError(code, "查询诊断监听端口失败")
    raise OSError("诊断监听表持续变化")


class _ListenerMonitor:
    """采样与 communicate 并行，避免阻塞管道。短命监听可能漏采，原包用例另设下限。"""
    def __init__(self, sample):
        self.sample = sample
        self.ports = set()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._watch, daemon=True)
        self.error = None

    def _watch(self):
        try:
            while not self.stop.is_set():
                self.ports.update(self.sample())
                self.stop.wait(.01)
        except Exception as error:
            self.error = error

    def communicate(self, process, timeout):
        self.thread.start()
        try:
            return process.communicate(timeout=timeout)
        finally:
            self.stop.set()
            self.thread.join()


def _run_linux(args: list[str], cwd: str | None, env: dict[str, str] | None, timeout: float):
    started = time.monotonic()
    process = subprocess.Popen(
        args,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    pidfd: int | None = None
    root_token: int | None = None
    timed_out = False
    residual = False
    cleanup_attempted = False
    observed: set[int] = set()
    errors: list[str] = []
    remaining_rows: list[dict[str, object]] | None = []
    try:
        pidfd = _open_pidfd(process.pid)
        root = _read_linux_row(process.pid)
        if root is not None and root.get("alive") is True:
            root_token = int(root["start_token"])
        try:
            monitor = _ListenerMonitor(lambda: _linux_listeners(process.pid))
            output, _ = monitor.communicate(process, timeout)
            stdout = _decode(output)
            rows, scan_error = _scan_linux_session(process.pid)
            if scan_error is not None:
                _note_error(errors, scan_error)
                remaining_rows = None
            else:
                assert rows is not None
                observed.update(pid for pid in rows if pid != process.pid)
                if rows:
                    residual = True
                    cleanup_attempted = True
                    extra, remaining_rows, cleanup_errors = _cleanup_linux_session(
                        process,
                        process.pid,
                    )
                    observed.update(extra)
                    for error in cleanup_errors:
                        _note_error(errors, error)
                else:
                    remaining_rows = []
        except subprocess.TimeoutExpired:
            timed_out = True
            cleanup_attempted = True
            extra, remaining_rows, cleanup_errors = _cleanup_linux_session(
                process,
                process.pid,
            )
            observed.update(extra)
            for error in cleanup_errors:
                _note_error(errors, error)
            stdout = _finish_communication(process)
    except BaseException:
        _cleanup_linux_session(process, process.pid)
        try:
            _finish_communication(process)
        except Exception:
            pass
        _close_fd(pidfd)
        raise

    if monitor.error is not None:
        _note_error(errors, monitor.error)
    observation_complete = not errors and remaining_rows is not None
    remaining_rows = remaining_rows or []
    if remaining_rows:
        residual = True
    tree_exited = None if not observation_complete else not remaining_rows
    reasons: list[str] = []
    if timed_out:
        reasons.append("timeout")
    if residual:
        reasons.append("residual_processes")
    if not observation_complete:
        reasons.append("observation_incomplete")
    elif tree_exited is not True:
        reasons.append("process_tree_not_exited")
    report = {
        "schema_version": SCHEMA_VERSION,
        "platform": "linux",
        "isolation": "linux_session",
        "root_pid": process.pid,
        "root_start_token": root_token,
        "timed_out": timed_out,
        "timeout_seconds": timeout,
        "elapsed_seconds": round(time.monotonic() - started, 6),
        "returncode": process.returncode,
        "observed_descendant_pids": sorted(observed),
        "remaining_pids": (
            sorted(int(row["pid"]) for row in remaining_rows)
            if observation_complete
            else None
        ),
        "remaining_processes": len(remaining_rows) if observation_complete else None,
        "cleanup_attempted": cleanup_attempted,
        "residual_processes_detected": residual,
        "process_tree_exited": tree_exited,
        "observation_complete": observation_complete,
        "guard_passed": not reasons,
        "failure_reasons": reasons,
        "errors": errors,
        "sampled_tcp_listeners": sorted(monitor.ports),
        "locks_released": None,
    }
    completed = subprocess.CompletedProcess(
        args=args,
        returncode=process.returncode,
        stdout=stdout,
        stderr="",
    )
    _close_fd(pidfd)
    return completed, report


def _run_windows(
    args: list[str],
    cwd: str | None,
    env: dict[str, str] | None,
    timeout: float,
):
    started = time.monotonic()
    job = _WindowsJob()
    process: subprocess.Popen | None = None
    assigned = False
    errors: list[str] = []
    cleanup_attempted = False
    timed_out = False
    residual = False
    active: int | None = None
    total: int | None = None
    stdout = ""
    wrapper = [
        sys.executable,
        "-I",
        "-c",
        _WRAPPER_CODE,
        json.dumps(args, ensure_ascii=True, separators=(",", ":")),
    ]

    try:
        process = subprocess.Popen(
            wrapper,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            creationflags=getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0),
        )
        process_handle = getattr(process, "_handle", None)
        if process_handle is None:
            raise RuntimeError("Windows Popen 未提供进程句柄")
        job.assign(process_handle)
        assigned = True
        active, total = job.query()
        if active != 1:
            raise RuntimeError(f"包装器未在 Job 中独占等待: active={active}")
        assert process.stdin is not None
        process.stdin.write(b"\x01")
        process.stdin.flush()
        process.stdin.close()
        process.stdin = None

        try:
            monitor = _ListenerMonitor(lambda: _windows_listeners(job))
            output, _ = monitor.communicate(process, timeout)
            stdout = _decode(output)
        except subprocess.TimeoutExpired:
            timed_out = True
            cleanup_attempted = True
            job.terminate()
            stdout = _finish_communication(process)
            active, total, query_error = _wait_windows_job(job, FINAL_WAIT_SECONDS)
            if query_error is not None:
                _note_error(errors, query_error)
        else:
            active, total, query_error = _wait_windows_job(job, NORMAL_SETTLE_SECONDS)
            if query_error is not None:
                _note_error(errors, query_error)
                cleanup_attempted = True
                job.terminate()
                active, total, query_error = _wait_windows_job(job, FINAL_WAIT_SECONDS)
                if query_error is not None:
                    _note_error(errors, query_error)
            else:
                if active:
                    residual = True
                    cleanup_attempted = True
                    job.terminate()
                    active, total, query_error = _wait_windows_job(job, FINAL_WAIT_SECONDS)
                    if query_error is not None:
                        _note_error(errors, query_error)

        if active is not None and active > 0:
            residual = True
    except BaseException:
        if process is not None:
            if assigned:
                try:
                    job.terminate()
                except Exception:
                    pass
            elif process.poll() is None:
                try:
                    process.kill()
                except OSError:
                    pass
            _close_stdin(process)
            try:
                process.wait(timeout=1)
            except (OSError, subprocess.TimeoutExpired):
                pass
            _close_pipes(process)
        raise
    finally:
        job.close()

    assert process is not None
    if monitor.error is not None:
        _note_error(errors, monitor.error)
    observation_complete = not errors and active is not None
    tree_exited = None if not observation_complete else active == 0
    reasons: list[str] = []
    if timed_out:
        reasons.append("timeout")
    if residual:
        reasons.append("residual_processes")
    if not observation_complete:
        reasons.append("observation_incomplete")
    elif tree_exited is not True:
        reasons.append("process_tree_not_exited")
    report = {
        "schema_version": SCHEMA_VERSION,
        "platform": "windows",
        "isolation": "windows_job",
        "root_pid": process.pid,
        "root_start_token": None,
        "timed_out": timed_out,
        "timeout_seconds": timeout,
        "elapsed_seconds": round(time.monotonic() - started, 6),
        "returncode": process.returncode,
        "observed_descendant_pids": [],
        "remaining_pids": [] if observation_complete and active == 0 else None,
        "remaining_processes": active if observation_complete else None,
        "cleanup_attempted": cleanup_attempted,
        "residual_processes_detected": residual,
        "process_tree_exited": tree_exited,
        "observation_complete": observation_complete,
        "guard_passed": not reasons,
        "failure_reasons": reasons,
        "job_active_processes": active,
        "job_total_processes": total,
        "errors": errors,
        "sampled_tcp_listeners": sorted(monitor.ports),
        "locks_released": None,
    }
    completed = subprocess.CompletedProcess(
        args=args,
        returncode=process.returncode,
        stdout=stdout,
        stderr="",
    )
    return completed, report


def run_guarded(
    command: list[str],
    *,
    cwd,
    env,
    timeout,
) -> tuple[subprocess.CompletedProcess[str], dict]:
    """运行命令并监护其整个子进程树，stdout/stderr 合并保序输出。"""
    args = _validated_command(command)
    cwd_value = _validated_cwd(cwd)
    env_value = _validated_env(env)
    timeout_value = _validated_timeout(timeout)
    platform = stability.current_platform()
    if platform == "linux":
        return _run_linux(args, cwd_value, env_value, timeout_value)
    if platform == "windows":
        return _run_windows(args, cwd_value, env_value, timeout_value)
    raise ValueError(f"不支持的平台: {platform}")
