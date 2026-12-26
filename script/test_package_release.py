"""Standard-library tests for package_release.py."""

import hashlib, io, json, shutil, subprocess, tempfile, unittest
from pathlib import Path
from unittest import mock

import candidate_gate as gate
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

    def make_binaries(self, platform, profile="debug", parent=None):
        binaries = self.base / (parent or f"bin-{platform}") / profile
        binaries.mkdir(parents=True)
        for item in release.BINARIES[platform]:
            path = binaries / item
            path.write_bytes(item.encode())
            path.chmod(0o755)
        return binaries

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

    def test_installation_report_is_candidate_gate_compatible(self):
        for platform in ("linux", "windows"):
            with self.subTest(platform=platform):
                binaries = self.make_binaries(platform, "release", f"release-{platform}")
                package = self.base / f"installation-package-{platform}"
                report = self.base / f"installation-{platform}.json"
                seen = []

                def smoke(candidate, target, version):
                    seen.append((candidate, target, version))
                    self.assertFalse(report.exists())
                    release.verify_package(candidate, target, smoke=False)

                with (
                    mock.patch.object(release, "UI_SOURCE", self.ui),
                    mock.patch.object(release, "_workspace_version", return_value="0.4.0"),
                    mock.patch.object(release, "_commit", return_value="abc1234"),
                    mock.patch.object(release, "_runs_here", return_value=True),
                    mock.patch.object(release, "run_smoke", side_effect=smoke),
                ):
                    release.create_package(
                        binaries,
                        package,
                        platform,
                        smoke=True,
                        installation_report=report,
                    )

                self.assertEqual(len(seen), 1)
                payload = json.loads(report.read_text(encoding="utf-8"))
                digest = hashlib.sha256((package / "SHA256SUMS").read_bytes()).hexdigest()
                self.assertEqual(payload["manifest_sha256"], digest)
                self.assertEqual(payload["release_type"], "release")
                self.assertIs(payload["installed"], True)
                self.assertIs(payload["uninstall_preserved_data"], True)
                normalized, failures = gate._check_report(
                    "installation",
                    payload,
                    self.base,
                    "abc1234",
                    {platform: digest},
                )
                self.assertEqual(failures, [])
                self.assertEqual(normalized["status"], "passed")
                release.verify_package(package, platform, smoke=False)

    def test_cli_flag_requests_installation_report_after_new_package(self):
        binaries = self.base / "release"
        package = self.base / "new-package"
        report = self.base / "installation.json"
        with mock.patch.object(release, "create_package") as create:
            release.main(
                [
                    "--bin-dir",
                    str(binaries),
                    "--out",
                    str(package),
                    "--platform",
                    "linux",
                    "--installation-report",
                    str(report),
                ]
            )
        create.assert_called_once_with(
            binaries,
            package,
            "linux",
            installation_report=report,
        )

    def test_installation_report_rejects_debug_nonlocal_and_unsmoked(self):
        cases = [
            ("debug", "linux", True, "release"),
            ("release", "linux", False, "smoke"),
            ("release", "windows", True, "本机 smoke"),
        ]
        for profile, platform, smoke, expected in cases:
            with self.subTest(profile=profile, platform=platform, smoke=smoke):
                binaries = self.make_binaries(
                    platform,
                    profile,
                    f"reject-{profile}-{platform}-{smoke}",
                )
                package = self.base / f"reject-package-{profile}-{platform}-{smoke}"
                report = self.base / f"reject-report-{profile}-{platform}-{smoke}.json"
                runs_here = mock.Mock(return_value=False if platform == "windows" else True)
                with (
                    mock.patch.object(release, "UI_SOURCE", self.ui),
                    mock.patch.object(release, "_workspace_version", return_value="0.4.0"),
                    mock.patch.object(release, "_commit", return_value="abc1234"),
                    mock.patch.object(release, "_runs_here", runs_here),
                ):
                    with self.assertRaisesRegex(ValueError, expected):
                        release.create_package(
                            binaries,
                            package,
                            platform,
                            smoke=smoke,
                            installation_report=report,
                        )
                self.assertFalse(package.exists())
                self.assertFalse(report.exists())

    def test_installation_report_verifies_commit_before_package_publish(self):
        binaries = self.make_binaries("linux", "release", "bad-commit")
        package = self.base / "bad-commit-package"
        report = self.base / "bad-commit.json"

        def corrupt(candidate, _platform, _version):
            (candidate / "COMMIT").write_text("wrong-commit\n", encoding="utf-8")

        with (
            mock.patch.object(release, "UI_SOURCE", self.ui),
            mock.patch.object(release, "_workspace_version", return_value="0.4.0"),
            mock.patch.object(release, "_commit", return_value="abc1234"),
            mock.patch.object(release, "_runs_here", return_value=True),
            mock.patch.object(release, "run_smoke", side_effect=corrupt),
        ):
            with self.assertRaisesRegex(ValueError, "COMMIT"):
                release.create_package(
                    binaries,
                    package,
                    "linux",
                    smoke=True,
                    installation_report=report,
                )
        self.assertFalse(package.exists())
        self.assertFalse(report.exists())

    def test_installation_report_cannot_reuse_or_pollute_package(self):
        package = self.make_package("linux", "existing")
        existing_report = self.base / "confirmed.json"
        output = self.base / "unused"
        binaries = self.base / "unused" / "release"
        with self.assertRaisesRegex(ValueError, "重叠"):
            release.create_package(
                binaries,
                output,
                "linux",
                smoke=True,
                installation_report=output / "installation.json",
            )
        self.assertFalse(output.exists())

        existing_report.write_text("keep", encoding="utf-8")
        with self.assertRaises(FileExistsError):
            release.create_package(
                binaries,
                output,
                "linux",
                smoke=True,
                installation_report=existing_report,
            )
        self.assertEqual(existing_report.read_text(encoding="utf-8"), "keep")
        self.assertFalse(output.exists())

        reused = self.base / "should-not-exist.json"
        with self.assertRaises(FileExistsError):
            release.create_package(
                binaries,
                package,
                "linux",
                smoke=True,
                installation_report=reused,
            )
        self.assertFalse(reused.exists())
        release.verify_package(package, "linux", smoke=False)

        reused = self.base / "reused.json"
        with mock.patch("sys.stderr", new=io.StringIO()):
            with self.assertRaises(SystemExit) as failure:
                release.main(
                    [
                        "--verify",
                        str(package),
                        "--installation-report",
                        str(reused),
                    ]
                )
        self.assertEqual(failure.exception.code, 1)
        self.assertFalse(reused.exists())
        release.verify_package(package, "linux", smoke=False)

    def test_layout_metadata_and_hashes(self):
        for platform in ("windows", "linux"):
            with self.subTest(platform=platform):
                package = self.make_package(platform, f"out-{platform}")
                for name, source in release.FIXTURES.items():
                    self.assertEqual((package / "demo" / name).read_bytes(), source.read_bytes())
                for name in release.BINARIES[platform]:
                    self.assertTrue((package / name).is_file())
                for name, source in release.SKILLS.items():
                    self.assertEqual(
                        (package / "skills" / name / "SKILL.md").read_bytes(),
                        source.read_bytes(),
                    )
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

    def test_script_worker_and_skills_are_required_and_source_checked(self):
        worker = {"windows": "openape-script-worker.exe", "linux": "openape-script-worker"}
        for platform in ("windows", "linux"):
            with self.subTest(platform=platform):
                package = self.make_package(platform, f"required-{platform}")
                assets = [worker[platform]] + [
                    f"skills/{name}/SKILL.md" for name in release.SKILLS
                ]
                for relative in assets:
                    candidate = self.base / f"missing-{platform}-{relative.replace('/', '-')}"
                    shutil.copytree(package, candidate)
                    (candidate / relative).unlink()
                    lines = (candidate / "SHA256SUMS").read_text().splitlines()
                    kept = [line for line in lines if not line.endswith(f"  {relative}")]
                    (candidate / "SHA256SUMS").write_text("\n".join(kept) + "\n")
                    with self.assertRaisesRegex(ValueError, "包缺少文件"):
                        release.verify_package(candidate, platform, smoke=False)
                binaries = self.make_binaries(platform, "debug", f"missing-src-{platform}")
                (binaries / worker[platform]).unlink()
                with mock.patch.object(release, "UI_SOURCE", self.ui):
                    with self.assertRaisesRegex(FileNotFoundError, worker[platform]):
                        release.create_package(
                            binaries,
                            self.base / f"no-worker-{platform}",
                            platform,
                            smoke=False,
                        )
                binaries = self.make_binaries(platform, "debug", f"no-skill-{platform}")
                missing_skill = self.base / f"missing-{platform}-SKILL.md"
                with (
                    mock.patch.object(release, "UI_SOURCE", self.ui),
                    mock.patch.object(release, "SKILLS", {"openape-script": missing_skill}),
                ):
                    with self.assertRaisesRegex(FileNotFoundError, "missing"):
                        release.create_package(
                            binaries,
                            self.base / f"no-skill-out-{platform}",
                            platform,
                            smoke=False,
                        )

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
