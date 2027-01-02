"""只模拟卷信息，进程组测试使用真实的 Python 休眠进程。"""

import argparse
import contextlib
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch

if __package__:
    from . import wsl_budget as budget
else:
    import wsl_budget as budget


class BudgetTests(unittest.TestCase):
    def setUp(self):
        tmp = Path(__file__).resolve().parents[1] / "tmp"
        tmp.mkdir(exist_ok=True)
        directory = tempfile.TemporaryDirectory(dir=tmp)
        self.addCleanup(directory.cleanup)
        self.build = Path(directory.name)
        self.host = Path("/mnt/d")
        self.args = argparse.Namespace(host_drive="D", host_gib=80, system_gib=24,
                                       build_root=self.build, check=True, command=[])
        self.argv = ["--host-drive", "D", "--build-root", str(self.build)]
        self.table = {
            self.host: ("1", "/", "9p", r"D:\134", "rw,aname=drvfs;path=D:"),
            budget.SYSTEM: ("2", "/", "drvfs", "C:", "rw"),
            budget.ROOT: ("3", "/", "ext4", "/dev/root", "rw"),
            self.build: ("4", "/", "ext4", "/dev/loop0", "rw"),
        }
        self.space = {p: SimpleNamespace(total=56 * budget.GIB, free=100 * budget.GIB)
                      for p in self.table}
        self.space[self.build].free = 50 * budget.GIB
        self.devices = dict(zip(self.table, range(4)))
        self.enterContext(patch.object(budget, "mounts", return_value=self.table))
        self.enterContext(patch.object(budget.shutil, "disk_usage", side_effect=self.space.get))
        self.enterContext(patch.object(budget, "mount_device", side_effect=self.devices.get))

    def test_cli(self):
        with contextlib.redirect_stderr(io.StringIO()):
            for argv in (self.argv[2:] + ["--check"], self.argv[:2] + ["--check"],
                         self.argv, self.argv + ["--check", "--", "cmd"],
                         self.argv + ["--system-gib", "0", "--check"]):
                with self.subTest(argv=argv), self.assertRaises(SystemExit):
                    budget.main(argv)
        with patch.object(subprocess, "Popen") as launch:
            self.assertEqual(budget.main(self.argv + ["--check"]), 0)
            launch.assert_not_called()
        self.assertEqual(list(self.build.iterdir()), [])

    def test_limits(self):
        for path, minimum in zip(self.table, (80, 24, 40, 6)):
            with self.subTest(path=path):
                usage = self.space[path]
                usage.free = minimum * budget.GIB
                with self.assertRaisesRegex(RuntimeError, "可用"):
                    budget.check(self.args)
                usage.free += 1
                budget.check(self.args)
        self.space[self.build].total += 1
        with self.assertRaisesRegex(RuntimeError, "56 GiB"):
            budget.check(self.args)

    def test_host_on_system_drive(self):
        del self.table[self.host]
        argv = ["--host-drive", "C", "--build-root", str(self.build), "--check"]
        with contextlib.redirect_stderr(io.StringIO()):
            for extra, limit in (([], 80), (["--system-gib", "90"], 90)):
                self.space[budget.SYSTEM].free = limit * budget.GIB
                self.assertEqual(budget.main(argv + extra), 1)
                self.space[budget.SYSTEM].free += 1
                with patch.object(budget.shutil, "disk_usage", side_effect=self.space.get) as usage:
                    self.assertEqual(budget.main(argv + extra), 0)
                    self.assertEqual(usage.call_count, 3)
            self.devices[self.build] = self.devices[budget.SYSTEM]
            self.assertEqual(budget.main(argv), 1)
            self.assertEqual(budget.main(["--host-drive", "C", "--build-root", "/mnt/c", "--check"]), 1)

    def test_mount_identity(self):
        for path in list(self.table):
            with self.subTest(path=path):
                entry = self.table.pop(path)
                with self.assertRaisesRegex(RuntimeError, "挂载点"):
                    budget.check(self.args)
                self.table[path] = entry
        self.table[self.host] = self.table[budget.SYSTEM]
        with self.assertRaisesRegex(RuntimeError, "Windows D"):
            budget.check(self.args)

    def test_independent_volume(self):
        self.devices[self.build] = self.devices[budget.ROOT]
        with self.assertRaisesRegex(RuntimeError, "独立卷"):
            budget.check(self.args)
        self.devices[self.build] = 4
        self.table[self.build / "tmp"] = self.table[budget.ROOT]
        with self.assertRaisesRegex(RuntimeError, "嵌套挂载"):
            budget.check(self.args)

    def test_symlinks(self):
        for name in ("target", "tmp"):
            path = self.build / name
            path.symlink_to(self.build / "missing")
            with self.assertRaisesRegex(RuntimeError, "普通目录"):
                budget.check(self.args)
            path.unlink()

    def test_environment_and_exit(self):
        command = [sys.executable, "-B", "-c", """
import os, sys
from pathlib import Path
root = Path(sys.argv[1])
for key in ('TMPDIR', 'TMP', 'TEMP'):
    assert Path(os.environ[key]) == root / 'tmp' and (root / 'tmp').is_dir()
for key in ('CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'CARGO_BUILD_BUILD_DIR'):
    assert Path(os.environ[key]) == root / 'target' and (root / 'target').is_dir()
for key in ('CARGO_INCREMENTAL', 'CARGO_PROFILE_DEV_DEBUG', 'CARGO_PROFILE_TEST_DEBUG'):
    assert os.environ[key] == '0'
sys.exit(17)
""", str(self.build)]
        external = dict.fromkeys(("TMPDIR", "TMP", "TEMP", "CARGO_TARGET_DIR",
                                  "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"), "/")
        with patch.dict(os.environ, external, clear=True):
            self.assertEqual(budget.main(self.argv + ["--"] + command), 17)

    def test_monitor_stops_only_job_group(self):
        marker = self.build / "ready"
        command = [sys.executable, "-B", "-c", """
import os, signal, sys, time
from pathlib import Path
if not os.fork():
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    pending = Path(sys.argv[1]).with_suffix('.pending')
    pending.write_text(f'{os.getppid()} {os.getpid()}')
    pending.rename(sys.argv[1])
time.sleep(10)
""", str(marker)]
        self.args.command = command
        self.args.check = False

        def monitor():
            if marker.exists():
                self.space[self.host].free = 0
            return self.table

        with subprocess.Popen([sys.executable, "-B", "-c", "import time; time.sleep(15)"]) as other:
            try:
                with patch.object(budget, "mounts", side_effect=monitor), patch.object(budget, "INTERVAL", 0.05):
                    with self.assertRaisesRegex(RuntimeError, "可用"):
                        budget.run(self.args)
                self.assertIsNone(other.poll())
                for pid in marker.read_text().split():
                    status = Path(f"/proc/{pid}/stat")
                    for _ in range(100):
                        try:
                            if status.read_text().split()[2] == "Z":
                                break
                        except FileNotFoundError:
                            break
                        time.sleep(0.01)
                    else:
                        self.fail(f"作业进程 {pid} 仍在运行")
            finally:
                other.kill()


class PathTests(unittest.TestCase):
    def test_link_to_real_mount(self):
        tmp = Path(__file__).resolve().parents[1] / "tmp"
        with tempfile.TemporaryDirectory(dir=tmp) as directory:
            link = Path(directory) / "link"
            link.symlink_to("/")
            with self.assertRaisesRegex(RuntimeError, "符号链接"):
                budget.mount_device(link)
            with self.assertRaisesRegex(RuntimeError, "挂载点"):
                budget.mount_device(Path(directory))


if __name__ == "__main__":
    unittest.main()
