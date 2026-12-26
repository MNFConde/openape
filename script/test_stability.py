"""Standard-library tests for stability.py."""

from __future__ import annotations

import contextlib
import io
import json
import os
import signal
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import stability

ROOT = Path(__file__).resolve().parents[1]


class PacedLines:
    def __init__(self, lines, state, delay=0.025):
        self.lines = lines
        self.state = state
        self.delay = delay

    def __iter__(self):
        for line in self.lines:
            time.sleep(self.delay)
            yield line
        self.state["exit_event"].wait()
        if self.state["returncode"] is None:
            self.state["returncode"] = self.state["expected_returncode"]


class FakeProcess:
    def __init__(self, lines, returncode=0, pid=4242, delay=0.025):
        self.pid = pid
        self.exit_event = threading.Event()
        self.state = {
            "returncode": None,
            "expected_returncode": returncode,
            "exit_event": self.exit_event,
        }
        self.stdout = PacedLines(lines, self.state, delay)
        self.returncode = None
        self.daemon_metric_calls = 0

    def release_exit(self):
        self.exit_event.set()

    def note_daemon_metric(self, release_after):
        self.daemon_metric_calls += 1
        if self.daemon_metric_calls == release_after:
            self.release_exit()

    def synchronized_metric_reader(self, reader, release_after=1):
        daemon_pid = next(
            (
                int(line.split()[1])
                for line in self.stdout.lines
                if line.startswith("SOAK_START ")
            ),
            9001,
        )

        def read(pid, platform):
            try:
                return reader(pid, platform)
            finally:
                if pid == daemon_pid:
                    self.note_daemon_metric(release_after)

        return read

    def synchronized_info_reader(self, reader, release_after=1):
        calls = 0

        def read(pid, platform):
            nonlocal calls
            try:
                return reader(pid, platform)
            finally:
                calls += 1
                if calls == release_after:
                    self.release_exit()

        return read

    def poll(self):
        if self.exit_event.is_set() and self.state["returncode"] is None:
            self.state["returncode"] = self.state["expected_returncode"]
        self.returncode = self.state["returncode"]
        return self.returncode

    def wait(self, timeout=None):
        return self.poll()

    def kill(self):
        self.state["returncode"] = self.state["expected_returncode"] = -9
        self.exit_event.set()

    def terminate(self):
        self.state["returncode"] = self.state["expected_returncode"] = -15
        self.exit_event.set()


def child_info(pid, parent_pid, token=71, alive=True):
    return {
        "pid": pid,
        "ppid": parent_pid,
        "start_token": token,
        "alive": alive,
    }


class StabilityTests(unittest.TestCase):
    def setUp(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / "tmp")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.binary = self.base / "runtime_e2e"
        self.binary.write_bytes(b"test fixture")

    def process_reader_for(self, process, token=71):
        def read(pid, _platform):
            if process.poll() is not None:
                return None
            return child_info(pid, process.pid, token)

        return read

    def test_linux_proc_reads_rss_and_fd_count(self):
        proc = self.base / "proc"
        pid_dir = proc / "123"
        pid_dir.mkdir(parents=True)
        (pid_dir / "status").write_text("Name:\ttest\nVmRSS:\t  42 kB\n", encoding="utf-8")
        fds = pid_dir / "fd"
        fds.mkdir()
        for index in range(3):
            (fds / str(index)).write_text("", encoding="utf-8")
        self.assertEqual(
            stability.read_linux_metrics(123, proc),
            {"rss_bytes": 42 * 1024, "handles": 3},
        )
        self.assertEqual(
            stability.read_linux_metrics(999, proc),
            {"rss_bytes": None, "handles": None},
        )

    def test_windows_ctypes_metrics_use_working_set_and_handle_count(self):
        kernel = mock.Mock()
        psapi = mock.Mock()
        kernel.OpenProcess.return_value = 99

        def memory(_handle, pointer, _size):
            pointer._obj.WorkingSetSize = 8192
            return 1

        def handles(_handle, pointer):
            pointer._obj.value = 7
            return 1

        psapi.GetProcessMemoryInfo.side_effect = memory
        kernel.GetProcessHandleCount.side_effect = handles
        result = stability.read_windows_metrics(123, kernel32=kernel, psapi=psapi)
        self.assertEqual(result, {"rss_bytes": 8192, "handles": 7})
        kernel.OpenProcess.assert_called_once_with(0x0410, False, 123)
        kernel.CloseHandle.assert_called_once_with(99)

    def test_linux_process_info_checks_parent_start_and_lifecycle(self):
        proc = self.base / "proc"
        pid_dir = proc / "123"
        pid_dir.mkdir(parents=True)
        tail = ["S", "4242"] + ["0"] * 17 + ["987654"]
        (pid_dir / "stat").write_text(
            "123 (odd ) process name) " + " ".join(tail) + "\n",
            encoding="utf-8",
        )
        self.assertEqual(
            stability.read_linux_process_info(123, proc),
            {
                "pid": 123,
                "ppid": 4242,
                "start_token": 987654,
                "alive": True,
            },
        )
        tail[0] = "Z"
        (pid_dir / "stat").write_text(
            "123 (odd ) process name) " + " ".join(tail) + "\n",
            encoding="utf-8",
        )
        self.assertFalse(stability.read_linux_process_info(123, proc)["alive"])
        self.assertIsNone(stability.read_linux_process_info(999, proc))

    def test_windows_process_info_checks_parent_creation_and_liveness(self):
        kernel = mock.Mock()
        kernel.CreateToolhelp32Snapshot.return_value = 99

        def first(_snapshot, pointer):
            pointer._obj.pid = 123
            pointer._obj.parent_pid = 4242
            return 1

        def times(_handle, created, *_rest):
            created._obj.high = 7
            created._obj.low = 0x1234
            return 1

        kernel.Process32FirstW.side_effect = first
        kernel.OpenProcess.return_value = 88
        kernel.GetProcessTimes.side_effect = times
        kernel.WaitForSingleObject.return_value = 0x102
        self.assertEqual(
            stability.read_windows_process_info(123, kernel32=kernel),
            {
                "pid": 123,
                "ppid": 4242,
                "start_token": (7 << 32) | 0x1234,
                "alive": True,
            },
        )
        self.assertEqual(
            kernel.CloseHandle.call_args_list,
            [mock.call(99), mock.call(88)],
        )
        kernel.WaitForSingleObject.return_value = 0
        self.assertFalse(
            stability.read_windows_process_info(123, kernel32=kernel)["alive"]
        )

    def test_run_soak_uses_fixed_command_env_and_pilot_report(self):
        captured = {}
        counts = {"test": 0, "daemon": 0}

        def reader(pid, _platform):
            role = "test" if pid == 4242 else "daemon"
            counts[role] += 1
            return {
                "rss_bytes": 1000 + counts[role] * 100,
                "handles": 10 + counts[role],
            }

        process = FakeProcess([
            "SOAK_START 9001\n",
            "SOAK_DONE 17 2345\n",
            "test dynamic_udp_session_records_and_reopens_mf4 ... ok\n",
        ])

        def launch(argv, **kwargs):
            captured.update(argv=argv, kwargs=kwargs)
            return process

        emitted = io.StringIO()
        report = stability.run_soak(
            self.binary,
            seconds=2,
            interval=0.01,
            commit="abc123",
            platform="linux",
            metric_reader=process.synchronized_metric_reader(reader, release_after=2),
            process_info_reader=self.process_reader_for(process),
            popen=launch,
            output_stream=emitted,
            timeout=2,
        )
        self.assertEqual(
            captured["argv"],
            [str(self.binary), stability.TEST_NAME, "--exact", "--nocapture"],
        )
        self.assertEqual(captured["kwargs"]["env"]["OPENAPE_SOAK_SECONDS"], "2")
        self.assertTrue(captured["kwargs"]["start_new_session"])
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["mode"], "pilot")
        self.assertIsNone(report["resource_passed"])
        self.assertFalse(report["resource_evaluated"])
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], True)
        self.assertIs(report["daemon_leftover"], False)
        self.assertEqual(report["duration_seconds"], 2.345)
        self.assertEqual(report["samples"], 17)
        self.assertEqual(report["dropped"], 0)
        self.assertIs(report["reopened"], True)
        self.assertNotIn("reconnect_count", report)
        self.assertGreaterEqual(len(report["resource_samples"]), 2)
        self.assertIn("SOAK_START 9001", emitted.getvalue())

    def test_thresholds_require_both_metrics_and_evaluate_resource_growth(self):
        count = 0
        active_process = {}

        def reader(pid, _platform):
            nonlocal count
            count += 1
            result = {"rss_bytes": 1000 + count * 100, "handles": 10 + count}
            if pid == 9001:
                active_process["value"].note_daemon_metric(2)
            return result

        def launch(_argv, **_kwargs):
            process = FakeProcess(
                ["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"],
                delay=0.1,
            )
            active_process["value"] = process
            return process

        def process_info(pid, _platform):
            process = active_process["value"]
            if process.poll() is not None:
                return None
            return child_info(pid, process.pid)

        common = dict(
            test_bin=self.binary,
            seconds=1,
            interval=0.01,
            commit="abc123",
            platform="linux",
            metric_reader=reader,
            process_info_reader=process_info,
            popen=launch,
            output_stream=io.StringIO(),
            timeout=2,
        )
        passed = stability.run_soak(
            **common,
            max_rss_growth_bytes=2000,
            max_handle_growth=100,
        )
        self.assertTrue(passed["resource_evaluated"])
        self.assertIs(passed["resource_passed"], True)
        self.assertEqual(passed["status"], "passed")

        failed = stability.run_soak(
            **common,
            max_rss_growth_bytes=0,
            max_handle_growth=0,
        )
        self.assertIs(failed["resource_passed"], False)
        self.assertEqual(failed["status"], "failed")

        partial = stability.run_soak(**common, max_rss_growth_bytes=1000)
        self.assertEqual(partial["mode"], "pilot")
        self.assertIsNone(partial["resource_passed"])
        self.assertTrue(partial["warnings"])

    def test_failed_test_never_claims_dropped_zero_or_reopened(self):
        process = FakeProcess(
            ["SOAK_START 9001\n", "SOAK_DONE 1 10\n", "assertion failed\n"],
            returncode=101,
        )
        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=0.01,
            commit="abc123",
            platform="linux",
            metric_reader=process.synchronized_metric_reader(
                lambda _pid, _platform: {"rss_bytes": 1, "handles": 1}
            ),
            process_info_reader=self.process_reader_for(process),
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
        )
        self.assertEqual(report["status"], "failed")
        self.assertIsNone(report["dropped"])
        self.assertIsNone(report["reopened"])

    def test_foreign_daemon_pid_is_not_sampled_or_cleaned_up(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])
        daemon_reads = 0

        def reader(pid, _platform):
            nonlocal daemon_reads
            if pid == 9001:
                daemon_reads += 1
            return {"rss_bytes": 1000, "handles": 10}

        with mock.patch.object(stability, "_cleanup_processes") as cleanup:
            report = stability.run_soak(
                self.binary,
                seconds=1,
                interval=1,
                commit="abc123",
                platform="windows",
                metric_reader=reader,
                process_info_reader=process.synchronized_info_reader(
                    lambda pid, _platform: child_info(pid, 777)
                ),
                popen=lambda _argv, **_kwargs: process,
                output_stream=io.StringIO(),
                timeout=2,
            )
        self.assertEqual(report["status"], "failed")
        self.assertFalse(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], False)
        self.assertIsNone(report["daemon_leftover"])
        self.assertEqual(daemon_reads, 0)
        self.assertTrue(any("不是测试进程" in error for error in report["errors"]))
        cleanup.assert_not_called()
        self.assertEqual(process.returncode, 0)

    def test_windows_child_lifecycle_passes_and_finishes_without_leftovers(self):
        captured = {}
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])

        def launch(_argv, **kwargs):
            captured.update(kwargs)
            return process

        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=1,
            commit="abc123",
            platform="windows",
            metric_reader=process.synchronized_metric_reader(
                lambda _pid, _platform: {"rss_bytes": 1000, "handles": 10}
            ),
            process_info_reader=self.process_reader_for(process),
            popen=launch,
            output_stream=io.StringIO(),
            timeout=2,
        )
        self.assertEqual(report["status"], "passed")
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], True)
        self.assertIs(report["daemon_leftover"], False)
        self.assertIn("creationflags", captured)

    def test_linux_parent_mismatch_is_rejected_without_sampling_daemon(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])
        daemon_reads = 0

        def reader(pid, _platform):
            nonlocal daemon_reads
            if pid == 9001:
                daemon_reads += 1
            return {"rss_bytes": 1000, "handles": 10}

        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=1,
            commit="abc123",
            platform="linux",
            metric_reader=reader,
            process_info_reader=process.synchronized_info_reader(
                lambda pid, _platform: child_info(pid, 9999)
            ),
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
        )
        self.assertEqual(report["status"], "failed")
        self.assertFalse(report["daemon_child_verified"])
        self.assertEqual(daemon_reads, 0)
        self.assertTrue(any("不是测试进程" in error for error in report["errors"]))

    def test_process_info_error_does_not_kill_healthy_execution(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])

        def broken_info(_pid, _platform):
            raise RuntimeError("proc unavailable")

        with mock.patch.object(stability, "_cleanup_processes") as cleanup:
            report = stability.run_soak(
                self.binary,
                seconds=1,
                interval=1,
                commit="abc123",
                platform="linux",
                metric_reader=process.synchronized_metric_reader(
                    lambda _pid, _platform: {"rss_bytes": 1000, "handles": 10}
                ),
                process_info_reader=process.synchronized_info_reader(broken_info),
                popen=lambda _argv, **_kwargs: process,
                output_stream=io.StringIO(),
                timeout=2,
            )
        self.assertEqual(report["status"], "failed")
        self.assertFalse(report["daemon_child_verified"])
        self.assertEqual(process.returncode, 0)
        self.assertTrue(any("无法核验" in error for error in report["errors"]))
        cleanup.assert_not_called()

    def test_reused_pid_is_not_sampled_during_active_monitoring(self):
        process = FakeProcess(
            ["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"],
            delay=0.1,
        )
        info_calls = 0
        daemon_reads = 0

        def process_info(pid, _platform):
            nonlocal info_calls
            info_calls += 1
            if info_calls == 1:
                return child_info(pid, process.pid, token=71)
            if info_calls == 2:
                return child_info(pid, process.pid, token=72)
            return None

        def reader(pid, _platform):
            nonlocal daemon_reads
            if pid == 9001:
                daemon_reads += 1
            return {"rss_bytes": 1000, "handles": 10}

        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=0.01,
            commit="abc123",
            platform="linux",
            metric_reader=reader,
            process_info_reader=process.synchronized_info_reader(
                process_info, release_after=2
            ),
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
        )
        self.assertEqual(report["status"], "failed")
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], False)
        self.assertIs(report["daemon_leftover"], False)
        self.assertEqual(daemon_reads, 1)
        self.assertTrue(any("不再对应最初的子进程" in error for error in report["errors"]))

    def test_final_check_reports_leftover_without_killing_reused_risk(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])
        identity = child_info(9001, process.pid, token=71)
        with mock.patch.object(stability, "_cleanup_processes") as cleanup:
            report = stability.run_soak(
                self.binary,
                seconds=1,
                interval=1,
                commit="abc123",
                platform="windows",
                metric_reader=process.synchronized_metric_reader(
                    lambda _pid, _platform: {"rss_bytes": 1000, "handles": 10}
                ),
                process_info_reader=lambda _pid, _platform: identity,
                popen=lambda _argv, **_kwargs: process,
                output_stream=io.StringIO(),
                timeout=2,
            )
        self.assertEqual(report["status"], "failed")
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], True)
        self.assertIs(report["daemon_leftover"], True)
        self.assertIsNone(report["dropped"])
        self.assertIsNone(report["reopened"])
        self.assertTrue(any("结束时仍存在" in error for error in report["errors"]))
        cleanup.assert_not_called()
        self.assertEqual(process.returncode, 0)

    def test_reused_pid_at_finish_is_not_reported_as_leftover(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])

        def process_info(pid, _platform):
            if process.poll() is not None:
                return child_info(pid, 9999, token=72)
            return child_info(pid, process.pid, token=71)

        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=1,
            commit="abc123",
            platform="linux",
            metric_reader=process.synchronized_metric_reader(
                lambda _pid, _platform: {"rss_bytes": 1000, "handles": 10}
            ),
            process_info_reader=process_info,
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
        )
        self.assertEqual(report["status"], "passed")
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], True)
        self.assertIs(report["daemon_leftover"], False)
        self.assertFalse(report["errors"])

    def test_windows_cleanup_only_targets_owned_test_process_tree(self):
        process = mock.Mock(pid=101)
        process.poll.return_value = None
        with mock.patch.object(stability, "_taskkill", return_value=True) as taskkill:
            stability._cleanup_processes(process, "windows")
        taskkill.assert_called_once_with(101)
        process.kill.assert_not_called()
        process.wait.assert_called_once_with(timeout=5)

    def test_windows_taskkill_uses_tree_flag(self):
        completed = mock.Mock(returncode=0)
        with mock.patch.object(stability.subprocess, "run", return_value=completed) as run:
            self.assertTrue(stability._taskkill(101))
        self.assertEqual(run.call_args.args[0], ["taskkill", "/PID", "101", "/T", "/F"])

    @unittest.skipUnless(os.name == "posix", "进程组清理用例需要 POSIX 会话")
    def test_linux_cleanup_uses_only_owned_process_group(self):
        process = mock.Mock(pid=101)
        process.poll.return_value = 0
        with (
            mock.patch.object(stability.os, "killpg") as killpg,
            mock.patch.object(stability.os, "kill") as os_kill,
            mock.patch.object(stability, "_process_group_exists", return_value=False),
        ):
            stability._cleanup_processes(process, "linux")
        killpg.assert_called_once_with(101, signal.SIGTERM)
        os_kill.assert_not_called()
        process.terminate.assert_not_called()
        process.kill.assert_not_called()

    @unittest.skipUnless(sys.platform.startswith("linux"), "需要 Linux /proc")
    def test_timeout_cleans_test_process_group_and_descendant(self):
        daemon_pid_file = self.base / "daemon.pid"
        script = self.base / "soak-fixture.py"
        script.write_text(
            f"#!{sys.executable}\n"
            "import pathlib, subprocess, sys, time\n"
            f"path = pathlib.Path({str(daemon_pid_file)!r})\n"
            f"child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
            "path.write_text(str(child.pid), encoding='utf-8')\n"
            "print('SOAK_START', child.pid, flush=True)\n"
            "time.sleep(60)\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        report = stability.run_soak(
            script,
            seconds=2,
            interval=0.02,
            commit="abc123",
            platform="linux",
            output_stream=io.StringIO(),
            timeout=0.25,
        )
        self.assertEqual(report["status"], "timeout")
        self.assertTrue(report["timed_out"])
        self.assertTrue(report["daemon_child_verified"])
        self.assertIs(report["daemon_identity_consistent"], True)
        self.assertIs(report["daemon_leftover"], False)
        daemon_pid = int(daemon_pid_file.read_text(encoding="utf-8"))
        deadline = time.monotonic() + 2
        while Path(f"/proc/{daemon_pid}").exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertFalse(Path(f"/proc/{daemon_pid}").exists())

    def test_short_soak_done_is_rejected_without_resource_pass(self):
        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 999\n"])
        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=1,
            commit="abc123",
            platform="linux",
            metric_reader=process.synchronized_metric_reader(
                lambda _pid, _platform: {"rss_bytes": 1000, "handles": 10}
            ),
            process_info_reader=self.process_reader_for(process),
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
            max_rss_growth_bytes=1000,
            max_handle_growth=10,
        )
        self.assertEqual(report["status"], "failed")
        self.assertTrue(report["resource_evaluated"])
        self.assertIs(report["resource_passed"], False)
        self.assertIsNone(report["dropped"])
        self.assertIsNone(report["reopened"])
        self.assertTrue(any("短于要求的" in error for error in report["errors"]))

    def test_thresholds_reject_metric_with_fewer_than_two_valid_samples(self):
        daemon_reads = 0

        def reader(pid, _platform):
            nonlocal daemon_reads
            handles = 10
            if pid == 9001:
                daemon_reads += 1
                handles = 10 if daemon_reads == 1 else None
            return {"rss_bytes": 1000, "handles": handles}

        process = FakeProcess(["SOAK_START 9001\n", "SOAK_DONE 3 1000\n"])
        report = stability.run_soak(
            self.binary,
            seconds=1,
            interval=1,
            commit="abc123",
            platform="linux",
            metric_reader=process.synchronized_metric_reader(reader),
            process_info_reader=self.process_reader_for(process),
            popen=lambda _argv, **_kwargs: process,
            output_stream=io.StringIO(),
            timeout=2,
            max_rss_growth_bytes=1000,
            max_handle_growth=10,
        )
        self.assertTrue(report["resource_evaluated"])
        self.assertIs(report["resource_passed"], False)
        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["resources"]["daemon"]["handles"]["samples"], 1)
        self.assertIn("句柄样本不足", " ".join(report["errors"]))

    def test_cli_saves_json_and_maps_status_to_exit_code(self):
        output = self.base / "reports" / "soak.json"
        report = {
            "status": "passed",
            "mode": "pilot",
        }
        with (
            mock.patch.object(stability, "current_platform", return_value="linux"),
            mock.patch.object(stability, "_git_commit", return_value="abc123"),
            mock.patch.object(stability, "run_soak", return_value=report) as run,
            contextlib.redirect_stdout(io.StringIO()) as stdout,
        ):
            code = stability.main([
                "--test-bin",
                str(self.binary),
                "--seconds",
                "5",
                "--interval",
                "0.5",
                "--output",
                str(output),
                "--commit",
                "abc123",
            ])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(output.read_text(encoding="utf-8")), report)
        self.assertEqual(stdout.getvalue(), "")
        self.assertEqual(run.call_args.kwargs["seconds"], 5)
        self.assertEqual(run.call_args.kwargs["interval"], 0.5)
        self.assertEqual(run.call_args.kwargs["commit"], "abc123")


if __name__ == "__main__":
    unittest.main()
