"""diagnostic_process.py 的纯标准库测试。"""

from __future__ import annotations

import json
import math
import os
import socket
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

import diagnostic_process


SUPPORTED_PLATFORM = sys.platform.startswith("linux") or sys.platform == "win32"


def linux_row(pid, ppid, pgid, sid, token, alive=True):
    return {
        "pid": pid,
        "ppid": ppid,
        "pgid": pgid,
        "sid": sid,
        "start_token": token,
        "alive": alive,
    }


class FakeJobApi:
    def __init__(self):
        self.active = 1
        self.total = 1
        self.limit_flags = 0
        self.assigned = []
        self.terminated = False
        self.closed = False

    def CreateJobObjectW(self, _attributes, _name):
        return 101

    def SetInformationJobObject(self, _job, _info_class, info_ref, _size):
        info = getattr(info_ref, "_obj", info_ref)
        self.limit_flags = int(info.BasicLimitInformation.LimitFlags)
        return 1

    def AssignProcessToJobObject(self, _job, handle):
        self.assigned.append(handle)
        return 1

    def QueryInformationJobObject(self, _job, _info_class, info_ref, _size, _returned):
        info = getattr(info_ref, "_obj", info_ref)
        info.ActiveProcesses = self.active
        info.TotalProcesses = self.total
        return 1

    def TerminateJobObject(self, _job, _exit_code):
        self.terminated = True
        self.active = 0
        return 1

    def CloseHandle(self, _handle):
        self.closed = True
        return 1


class DiagnosticProcessTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="openape-diag-process-")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.cwd = self.base / "working directory"
        self.cwd.mkdir()

    def stop_process(self, process):
        if process.poll() is None:
            try:
                process.kill()
            except OSError:
                pass
        try:
            process.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            pass

    def wait_for_file(self, path, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if path.is_file() and path.read_text(encoding="utf-8").strip():
                return True
            time.sleep(0.02)
        return False

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_success_merges_output_and_preserves_cwd_env_exit(self):
        payload_path = self.base / "payload.json"
        code = (
            "import json, os, pathlib, sys\n"
            "payload = {'cwd': os.path.realpath(os.getcwd()), "
            "'value': os.environ.get('OPENAPE_GUARD_TEST')}\n"
            f"pathlib.Path({str(payload_path)!r}).write_text("
            "json.dumps(payload), encoding='utf-8')\n"
            "print('first', flush=True)\n"
            "print('second', file=sys.stderr, flush=True)\n"
            "print('third', flush=True)\n"
        )
        completed, report = diagnostic_process.run_guarded(
            [sys.executable, "-c", code],
            cwd=self.cwd,
            env={**os.environ, "OPENAPE_GUARD_TEST": "环境值"},
            timeout=10,
        )

        payload = json.loads(payload_path.read_text(encoding="utf-8"))
        self.assertEqual(Path(payload["cwd"]), self.cwd.resolve())
        self.assertEqual(payload["value"], "环境值")
        self.assertEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout.splitlines(), ["first", "second", "third"])
        self.assertEqual(completed.stderr, "")
        self.assertTrue(report["guard_passed"])
        self.assertIs(report["timed_out"], False)
        self.assertIs(report["cleanup_attempted"], False)
        self.assertIs(report["process_tree_exited"], True)
        self.assertIs(report["observation_complete"], True)
        self.assertEqual(report["remaining_processes"], 0)
        self.assertEqual(report["remaining_pids"], [])
        self.assertEqual(report["sampled_tcp_listeners"], [])
        self.assertIsNone(report["locks_released"])

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_listener_is_owned_by_child_and_unrelated_listener_is_ignored(self):
        code = (
            "import socket,time; s=socket.socket(); s.bind(('127.0.0.1',0)); "
            "s.listen(); print(s.getsockname()[1], flush=True); time.sleep(.5)"
        )
        with socket.socket() as unrelated:
            unrelated.bind(("127.0.0.1", 0))
            unrelated.listen()
            completed, report = diagnostic_process.run_guarded(
                [sys.executable, "-c", code], cwd=self.cwd, env=None, timeout=10)
            self.assertTrue(report["guard_passed"], report)
            self.assertEqual(report["sampled_tcp_listeners"], [int(completed.stdout)])

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_listener_observer_error_blocks_success(self):
        sample = "_windows_listeners" if os.name == "nt" else "_linux_listeners"
        with mock.patch.object(diagnostic_process, sample, side_effect=OSError("拒绝采样")):
            completed, report = diagnostic_process.run_guarded(
                [sys.executable, "-c", "pass"], cwd=self.cwd, env=None, timeout=10)
        self.assertEqual(completed.returncode, 0)
        self.assertFalse(report["guard_passed"])
        self.assertIn("拒绝采样", report["errors"])

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_nonzero_exit_without_residual_keeps_command_status(self):
        completed, report = diagnostic_process.run_guarded(
            [sys.executable, "-c", "raise SystemExit(7)"],
            cwd=self.cwd,
            env=os.environ.copy(),
            timeout=10,
        )
        self.assertEqual(completed.returncode, 7)
        self.assertEqual(report["returncode"], 7)
        self.assertTrue(report["guard_passed"])
        self.assertFalse(report["timed_out"])
        self.assertFalse(report["cleanup_attempted"])
        self.assertTrue(report["process_tree_exited"])

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_timeout_cleans_owned_tree_without_touching_unrelated_process(self):
        sentinel = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(60)"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(self.stop_process, sentinel)
        child_pid_path = self.base / "timeout-child.pid"
        code = (
            "import pathlib, subprocess, sys, time\n"
            "child = subprocess.Popen([sys.executable, '-c', "
            "'import time; time.sleep(60)'], stdin=subprocess.DEVNULL, "
            "stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
            f"pathlib.Path({str(child_pid_path)!r}).write_text("
            "str(child.pid), encoding='utf-8')\n"
            "time.sleep(60)\n"
        )
        with mock.patch.multiple(
            diagnostic_process,
            POLL_INTERVAL_SECONDS=0.02,
            TERM_GRACE_SECONDS=0.2,
            FINAL_WAIT_SECONDS=3.0,
        ):
            _, report = diagnostic_process.run_guarded(
                [sys.executable, "-c", code],
                cwd=self.cwd,
                env=os.environ.copy(),
                timeout=2.0,
            )

        self.assertTrue(self.wait_for_file(child_pid_path))
        self.assertTrue(report["timed_out"])
        self.assertTrue(report["cleanup_attempted"])
        self.assertFalse(report["guard_passed"])
        self.assertTrue(report["process_tree_exited"])
        self.assertEqual(report["remaining_processes"], 0)
        self.assertEqual(report["remaining_pids"], [])
        self.assertIsNone(sentinel.poll(), "监护清理误伤了无关进程")

    @unittest.skipUnless(SUPPORTED_PLATFORM, "仅支持 Linux/WSL 与 Windows")
    def test_residual_after_parent_normal_exit_is_cleaned_and_fails_guard(self):
        child_pid_path = self.base / "residual-child.pid"
        code = (
            "import pathlib, subprocess, sys\n"
            "child = subprocess.Popen([sys.executable, '-c', "
            "'import time; time.sleep(60)'], stdin=subprocess.DEVNULL, "
            "stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
            f"pathlib.Path({str(child_pid_path)!r}).write_text("
            "str(child.pid), encoding='utf-8')\n"
        )
        with mock.patch.multiple(
            diagnostic_process,
            POLL_INTERVAL_SECONDS=0.02,
            TERM_GRACE_SECONDS=0.2,
            FINAL_WAIT_SECONDS=3.0,
        ):
            completed, report = diagnostic_process.run_guarded(
                [sys.executable, "-c", code],
                cwd=self.cwd,
                env=os.environ.copy(),
                timeout=10,
            )

        self.assertTrue(self.wait_for_file(child_pid_path))
        self.assertEqual(completed.returncode, 0)
        self.assertFalse(report["timed_out"])
        self.assertTrue(report["residual_processes_detected"])
        self.assertTrue(report["cleanup_attempted"])
        self.assertFalse(report["guard_passed"])
        self.assertTrue(report["process_tree_exited"])
        self.assertEqual(report["remaining_processes"], 0)
        self.assertEqual(report["remaining_pids"], [])

    def test_rejects_invalid_inputs_before_starting_process(self):
        with mock.patch.object(diagnostic_process.subprocess, "Popen") as popen:
            for command, timeout in (
                ([], 1),
                ([""], 1),
                (["echo", "bad\0value"], 1),
                (["echo"], 0),
                (["echo"], -1),
                (["echo"], True),
                (["echo"], math.nan),
                (["echo"], math.inf),
            ):
                with self.subTest(command=command, timeout=timeout):
                    with self.assertRaises(ValueError):
                        diagnostic_process.run_guarded(
                            command,
                            cwd=self.cwd,
                            env=None,
                            timeout=timeout,
                        )
            with self.assertRaises(ValueError):
                diagnostic_process.run_guarded(
                    ["echo"],
                    cwd=self.cwd,
                    env={"BAD": 1},
                    timeout=1,
                )
        popen.assert_not_called()

    def test_linux_session_selection_ignores_unrelated_session(self):
        rows = [
            linux_row(100, 1, 100, 100, 11),
            linux_row(101, 100, 100, 100, 12),
            linux_row(102, 101, 102, 102, 13),
            linux_row(200, 1, 200, 200, 14),
        ]
        selected = diagnostic_process._select_linux_session(rows, 100)
        self.assertEqual(set(selected), {100, 101})

        reused = [
            linux_row(100, 1, 1, 1, 99),
            linux_row(101, 1, 100, 100, 12),
        ]
        self.assertEqual(
            set(diagnostic_process._select_linux_session(reused, 100)),
            {101},
        )

    def test_windows_job_sets_limit_assigns_queries_and_terminates(self):
        api = FakeJobApi()
        with diagnostic_process._WindowsJob(api) as job:
            job.assign(42)
            api.active = 2
            api.total = 3
            self.assertEqual(job.query(), (2, 3))
            self.assertTrue(job.terminate())

        self.assertEqual(
            api.limit_flags & diagnostic_process._JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            diagnostic_process._JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        )
        self.assertEqual(api.assigned, [42])
        self.assertTrue(api.terminated)
        self.assertTrue(api.closed)


if __name__ == "__main__":
    unittest.main()
