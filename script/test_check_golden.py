"""check_golden.py 的纯标准库测试。"""

import hashlib
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout, redirect_stderr
from pathlib import Path

import check_golden as golden

ROOT = Path(__file__).resolve().parents[1]


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class GoldenCheckTests(unittest.TestCase):
    def setUp(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / "tmp", prefix="check-golden-")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)

    def write(self, relative: str, data: bytes) -> Path:
        path = self.base / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_repository_fixtures_match_fixed_baseline(self):
        self.assertEqual(len(golden.LOCKED_SHA256), 10)
        report = golden.check(ROOT)
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["expected_count"], 10)
        self.assertEqual(report["actual_count"], 10)
        self.assertEqual(report["differences"], [])

    def test_missing_extra_changed_and_non_text_are_fail_closed(self):
        files = {
            "fixtures/a/golden.json": b"golden\n",
            "fixtures/b/model.mf4": b"\x89MDF\x00\xff",
            "fixtures/c/firmware.ELF": b"\x7fELF\x00\x01",
        }
        expected = {path: digest(data) for path, data in files.items()}
        for path, data in files.items():
            self.write(path, data)
        self.write("fixtures/b/model.mf4", b"\x89MDF\x00\xfe")
        (self.base / "fixtures/c/firmware.ELF").unlink()
        self.write("fixtures/z/new-golden.bin", b"extra")
        self.write("fixtures/notes.txt", b"outside selector")

        before = dict(expected)
        report = golden.check(self.base, expected)
        self.assertFalse(report["ok"])
        by_path = {item["path"]: item for item in report["differences"]}
        self.assertEqual(by_path["fixtures/b/model.mf4"]["kind"], "changed")
        self.assertEqual(
            by_path["fixtures/b/model.mf4"]["actual_sha256"],
            digest(b"\x89MDF\x00\xfe"),
        )
        self.assertEqual(by_path["fixtures/c/firmware.ELF"]["kind"], "missing")
        self.assertEqual(
            by_path["fixtures/z/new-golden.bin"]["kind"],
            "unexpected",
        )
        self.assertNotIn("fixtures/notes.txt", by_path)
        self.assertEqual(expected, before)
        json.loads(golden.render(report))

    def test_report_cannot_overwrite_or_create_fixtures(self):
        existing = self.base / "output.json"
        existing.write_text("keep")
        fixture = self.base / "fixtures" / "new.json"
        fixture.parent.mkdir(exist_ok=True)
        for root, path in ((ROOT, existing), (self.base, fixture)):
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                code = golden.main(["--root", str(root), "--report", str(path)])
            self.assertEqual(code, 1)
        self.assertEqual(existing.read_text(), "keep")
        self.assertFalse(fixture.exists())

    def test_cli_emits_and_saves_json_report(self):
        report_path = self.base / "report.json"
        output = io.StringIO()
        with redirect_stdout(output):
            code = golden.main(["--root", str(ROOT), "--report", str(report_path)])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(output.getvalue()), json.loads(report_path.read_text()))
        self.assertTrue(json.loads(report_path.read_text())["ok"])

    def test_ci_commit_is_preserved_and_short_ids_fail(self):
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(golden.main(["--commit", "a" * 40]), 0)
        self.assertEqual(json.loads(output.getvalue())["commit"], "a" * 40)
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            golden.main(["--commit", "abcdef0"])

    def test_cli_returns_nonzero_and_still_saves_difference_report(self):
        (self.base / "fixtures").mkdir()
        report_path = self.base / "failed-report.json"
        output = io.StringIO()
        with redirect_stdout(output):
            code = golden.main(["--root", str(self.base), "--report", str(report_path)])
        self.assertEqual(code, 1)
        saved = json.loads(report_path.read_text())
        self.assertEqual(json.loads(output.getvalue()), saved)
        self.assertFalse(saved["ok"])
        self.assertTrue(all(item["kind"] == "missing" for item in saved["differences"]))


if __name__ == "__main__":
    unittest.main()
