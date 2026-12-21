"""Standard-library tests for package_release.py."""

import subprocess, tempfile, unittest
from pathlib import Path
from unittest import mock
import package_release as release

ROOT = Path(__file__).resolve().parents[1]

class ReleasePackageTests(unittest.TestCase):
    def setUp(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / "tmp")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.ui = self.base / "dist"
        self.ui.mkdir()
        (self.ui / "index.html").write_text("ok")

    def make_package(self, platform, name):
        binaries = self.base / f"bin-{platform}"
        binaries.mkdir(exist_ok=True)
        for item in release.BINARIES[platform]:
            path = binaries / item
            path.write_bytes(item.encode())
            path.chmod(0o755)
        out = self.base / name
        with mock.patch.object(release, "UI_SOURCE", self.ui):
            release.create_package(binaries, out, platform, smoke=False)
        return out

    def test_layout_metadata_and_hashes(self):
        for platform in ("windows", "linux"):
            with self.subTest(platform=platform):
                package = self.make_package(platform, f"out-{platform}")
                for name, source in release.FIXTURES.items():
                    self.assertEqual((package / "demo" / name).read_bytes(), source.read_bytes())
                for name in release.BINARIES[platform]:
                    self.assertTrue((package / name).is_file())
                self.assertEqual((package / "ui" / "index.html").exists(), platform == "linux")
                self.assertTrue(all((ROOT / name).read_text() in (package / "LICENSE").read_text() for name in ("LICENSE-MIT", "LICENSE-APACHE")))
                self.assertEqual((package / "VERSION").read_text().strip(), release._workspace_version())
                self.assertEqual((package / "COMMIT").read_text().strip(),
                    subprocess.check_output(["git", "-C", ROOT, "rev-parse", "HEAD"], text=True).strip())
                for name, source in release.FIXTURES.items():
                    self.assertEqual((package / "demo" / name).read_bytes(), source.read_bytes())
                release.verify_package(package, platform, smoke=False)
                lines = (package / "SHA256SUMS").read_text().splitlines()
                self.assertEqual(lines, sorted(lines, key=lambda line: line.split("  ", 1)[1]))

    def test_tampering_and_unsafe_manifest_paths_fail(self):
        package = self.make_package("linux", "tampered")
        (package / "openape").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            release.verify_package(package, "linux", smoke=False)
        original = (package / "SHA256SUMS").read_text()
        bad = self.make_package("linux", "traversal") / "SHA256SUMS"
        bad.write_text(original.replace("  openape\n", "  ../openape\n", 1))
        with self.assertRaisesRegex(ValueError, "非法清单路径"):
            release.verify_package(bad.parent, "linux", smoke=False)

    def test_symlink_and_nonempty_output_are_rejected(self):
        package = self.make_package("windows", "links")
        (package / "linked").write_text("x")
        with mock.patch.object(Path, "is_symlink", lambda path: path.name == "linked"):
            with self.assertRaisesRegex(ValueError, "非普通项"): release.verify_package(package, "windows", smoke=False)
        occupied = self.base / "occupied"
        occupied.mkdir()
        (occupied / "LICENSE").write_text("keep")
        with self.assertRaises(FileExistsError):
            release.create_package(self.base / "unused", occupied, "windows", smoke=False)
        self.assertEqual((occupied / "LICENSE").read_text(), "keep")

    def smoke(self, name, version="openape 1.2.3", pages=None, boot=True, projects=None, metrics=None):
        package = self.make_package("linux", name)
        state = self.base / f"state-{name}"
        state.mkdir()
        user = state / "user.json"
        user.write_text("keep")
        process = mock.Mock(returncode=None, poll=mock.Mock(return_value=None if boot else 1))
        response = mock.MagicMock(status=200)
        response.__enter__.return_value = response
        response.read.side_effect = pages or [b"ok\n", b"ok"] * 2
        opener = mock.Mock()
        opener.open.return_value = response
        completed = mock.Mock(stdout=version, stderr="")
        projects = projects or [("xcp:obs_rpm", "xcp:obs_flags"), ("can:00000100:EngineSpeed", "xcp:obs_flags")]
        metrics = metrics or [(5, 0), (3, 0)]
        calls = []
        for ids, (frames, drops) in zip(projects, metrics):
            calls.extend(({"measurements": {"items": [{"id": item} for item in ids]}},
                          {"daq_frames_total": frames, "dropped_frames_total": drops}))
        with (mock.patch.object(subprocess, "run", return_value=completed) as run,
              mock.patch.object(release, "_cli", side_effect=calls) as cli,
              mock.patch.object(subprocess, "Popen", return_value=process) as popen,
              mock.patch("urllib.request.build_opener", return_value=opener)):
            release.run_smoke(package, "linux", "1.2.3", state)
        return package, state, user, process, run, popen, opener, cli

    def test_smoke_metrics_and_external_state(self):
        package, state, user, process, run, popen, opener, cli = self.smoke("accepted")
        self.assertIn("--version", run.call_args.args[0])
        self.assertFalse(Path(run.call_args.kwargs["cwd"]).exists())
        self.assertNotEqual(Path(run.call_args.kwargs["cwd"]), package)
        first, second = (call.args[0] for call in popen.call_args_list)
        self.assertIn("--demo", first)
        self.assertIn("--static-dir", first)
        self.assertNotIn("--config", first)
        self.assertIn("--config", second)
        self.assertIn("--replay", second)
        self.assertIn("demo/desktop-demo.asc", second)
        self.assertIn("demo/typical.dbc", second)
        self.assertIn("demo/elf-export-golden.a2l", second)
        self.assertTrue(all(str(state) in map(str, call) for call in (first, second)))
        urls = []
        for command in (first, second):
            address = command[command.index("--listen") + 1]
            urls.extend((f"http://{address}/healthz", f"http://{address}/"))
        self.assertEqual([call.args[0] for call in opener.open.call_args_list], urls)
        self.assertEqual([call.args[3] for call in cli.call_args_list], ["project", "metrics"] * 2)
        self.assertEqual(user.read_text(), "keep")
        self.assertEqual(process.terminate.call_count, 2)

    def test_smoke_detects_damage_to_user_files(self):
        for target in ("config", "marker"):
            def corrupt(_clean, _platform, state, config=None):
                if config is not None:
                    path = config if target == "config" else next(state.glob("*/user-data"))
                    path.write_bytes(b"unexpected change")

            with self.subTest(target=target), mock.patch.object(release, "_check_session", corrupt):
                with self.assertRaisesRegex(ValueError, "外部配置或用户数据"):
                    self.smoke(f"damage-{target}")

    def test_smoke_rejections(self):
        good = [b"ok\n", b"ok", b"ok\n", b"ok"]
        cases = [
            ("version", {"version": "openape 9.9.9"}, "VERSION"),
            ("early-exit", {"boot": False}, "提前退出"),
            ("health", {"pages": [b"bad", *good[1:]]}, "健康检查"),
            ("index", {"pages": [good[0], b"bad", *good[2:]]}, "index.html"),
            ("project", {"projects": [("xcp:obs_rpm",)]}, "工程观测量"),
            ("dropped", {"metrics": [(3, 1), (3, 0)]}, "丢帧或回放计数越界"),
            ("replay-count", {"metrics": [(3, 0), (4, 0)]}, "丢帧或回放计数越界"),
        ]
        for name, options, error in cases:
            with self.subTest(case=name):
                with self.assertRaisesRegex(ValueError, error):
                    self.smoke(f"reject-{name}", **options)

if __name__ == "__main__":
    unittest.main()
