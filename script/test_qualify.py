"""候选作业的输入隔离与负向验收。"""
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import qualify


class QualificationTests(unittest.TestCase):
    def setUp(self):
        tmp = Path(__file__).resolve().parents[1] / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp)
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def run_action(self, action):
        with patch("sys.argv", ["qualify", action, "--root", str(self.root), "--commit", "a"*40]):
            return qualify.main()

    def test_missing_ci_jobs_block_even_when_manifest_passes(self):
        with patch.dict(os.environ, {"RESULTS": "{}"}), patch.object(
                qualify.candidate_gate, "evaluate",
                return_value=({"eligible_for_m9": True, "failures": []}, 0)):
            self.assertEqual(self.run_action("gate"), 1)
        report = json.loads((self.root / "summary.json").read_text())
        self.assertFalse(report["eligible_for_m9"])
        self.assertIn("endurance", report["failures"][0]["jobs"])

    def test_wrong_build_rejected_before_running_binary(self):
        folder = self.root / ("tests-" + qualify.stability.current_platform())
        folder.mkdir()
        qualify.write(folder / "build.json", {"commit": "old"})
        with self.assertRaises(ValueError):
            self.run_action("soak")

    def test_no_record_is_overwritten(self):
        path = self.root / "report.json"
        qualify.write(path, {"ok": False})
        with self.assertRaises(FileExistsError):
            qualify.write(path, {"ok": True})
        self.assertFalse(json.loads(path.read_text())["ok"])

    def test_cross_build_uses_target_executable_type(self):
        lines = []
        for name in ("runtime_e2e", "demo", "openaped"):
            exe = self.root / (name + ".exe")
            exe.write_bytes(b"test")
            lines.append(json.dumps({"reason": "compiler-artifact", "target": {"name": name},
                                     "executable": str(exe)}))
        with patch.object(qualify.subprocess, "check_output", return_value="\n".join(lines)):
            folder, platform = qualify.prepare(self.root, True)
        self.assertEqual(platform, "windows")
        self.assertTrue((folder / "openaped.exe").exists())
