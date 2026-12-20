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

    def test_smoke_page_and_external_state_survive_uninstall(self):
        package = self.make_package("linux", "smoke")
        state = self.base / "external-state"
        state.mkdir()
        user_data = state / "user.json"
        user_data.write_text("keep")
        process = mock.Mock(returncode=None, poll=mock.Mock(return_value=None))
        response = mock.MagicMock(status=200)
        response.__enter__.return_value = response
        response.read.side_effect = [b"ok\n", b"ok"]
        opener = mock.Mock()
        opener.open.return_value = response
        completed = mock.Mock(stdout="openape 1.2.3", stderr="")
        with (
            mock.patch.object(subprocess, "run", return_value=completed) as run,
            mock.patch.object(subprocess, "Popen", return_value=process) as popen,
            mock.patch("urllib.request.build_opener", return_value=opener),
        ):
            release.run_smoke(package, "linux", "1.2.3", state)
        self.assertIn("--version", run.call_args.args[0])
        self.assertNotEqual(Path(run.call_args.kwargs["cwd"]), package)
        self.assertTrue({"--demo", "--static-dir"}.issubset(popen.call_args.args[0]))
        self.assertIn(str(state), [str(arg) for arg in popen.call_args.args[0]])
        self.assertFalse(Path(run.call_args.kwargs["cwd"]).exists())
        self.assertEqual(user_data.read_text(), "keep")
        self.assertTrue(opener.open.call_args.args[0].endswith("/"))
        process.terminate.assert_called_once()

if __name__ == "__main__":
    unittest.main()
