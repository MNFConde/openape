"""Offline ZIP installation and reentry checks for mutation_download."""
from __future__ import annotations

import hashlib
import io
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

TOOL_DIR = Path(__file__).resolve().parent
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))
import mutation_download as download

TEMP_ROOT = Path(__file__).resolve().parents[1] / "tmp/p10cloud/runner"
TEMP_ROOT.mkdir(parents=True, exist_ok=True)
RUN_SHA = "a" * 40
ARTIFACT_NAME = f"p10-mutation-{RUN_SHA}-shard-0"


def zip_blob(entries: list[tuple[str | zipfile.ZipInfo, bytes]]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for name, data in entries:
            archive.writestr(name, data)
    return buffer.getvalue()


def artifact(raw: bytes, **overrides) -> dict:
    row = {"id": 81, "name": ARTIFACT_NAME, "size_in_bytes": len(raw),
           "digest": "sha256:" + hashlib.sha256(raw).hexdigest()}
    row.update(overrides)
    return row


class MutationDownloadTests(unittest.TestCase):
    def test_install_and_verified_reentry(self) -> None:
        raw = zip_blob([("points/one.json", b'{"status":"KILLED"}\n'),
                        ("control.json", b'{"passed":[]}\n')])
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as temp:
            root = Path(temp) / "artifacts"
            with patch.object(download, "gh_api", return_value=raw) as api:
                self.assertEqual(download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                    root, 1024 * 1024, 1024 * 1024), "downloaded")
                installed = root / "0"
                marker = json.loads((installed / ".download-verified.json").read_text())
                self.assertEqual(marker["run_sha"], RUN_SHA)
                self.assertEqual(marker["files"]["points/one.json"],
                                 hashlib.sha256(b'{"status":"KILLED"}\n').hexdigest())
                self.assertEqual(download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                    root, 1024 * 1024, 1024 * 1024), "skipped-verified")
                self.assertEqual(api.call_count, 1)

    def test_zip_slip_is_rejected_without_writing_outside_stage(self) -> None:
        raw = zip_blob([("../escape.txt", b"no")])
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as temp:
            base = Path(temp)
            root = base / "artifacts"
            with patch.object(download, "gh_api", return_value=raw):
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                                              root, 1024 * 1024, 1024 * 1024)
            self.assertFalse((base / "escape.txt").exists())
            self.assertFalse(root.exists())

    def test_archive_limit_digest_and_size_metadata_are_enforced(self) -> None:
        raw = zip_blob([("one", b"data")])
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as temp:
            root = Path(temp) / "artifacts"
            with patch.object(download, "gh_api", return_value=raw):
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                                              root, len(raw) - 1, 1024)
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(raw, digest="sha256:" + "0" * 64),
                                              RUN_SHA, 0, root, 1024, 1024)
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(raw, size_in_bytes=len(raw) + 1),
                                              RUN_SHA, 0, root, 1024, 1024)
            self.assertFalse(root.exists())

    def test_expanded_limit_and_zip_symlink_are_rejected(self) -> None:
        large = zip_blob([("large.bin", b"x" * 4096)])
        link = zipfile.ZipInfo("link")
        link.create_system = 3
        link.external_attr = (0o120777 << 16)
        symlink = zip_blob([(link, b"target")])
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as temp:
            root = Path(temp) / "artifacts"
            with patch.object(download, "gh_api", side_effect=[large, symlink]):
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(large), RUN_SHA, 0,
                                              root, 1024 * 1024, 128)
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(symlink), RUN_SHA, 1,
                                              root, 1024 * 1024, 1024 * 1024)
            self.assertFalse(root.exists())

    def test_existing_unverified_or_modified_destination_is_not_replaced(self) -> None:
        raw = zip_blob([("receipt.json", b"original")])
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as temp:
            root = Path(temp) / "artifacts"
            with patch.object(download, "gh_api", return_value=raw):
                download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                                          root, 1024 * 1024, 1024 * 1024)
                target = root / "0" / "receipt.json"
                target.write_bytes(b"tampered")
                with self.assertRaises(download.DownloadError):
                    download.install_artifact("gh", artifact(raw), RUN_SHA, 0,
                                              root, 1024 * 1024, 1024 * 1024)
                self.assertEqual(target.read_bytes(), b"tampered")

    def test_path_validator_rejects_absolute_drive_and_backslash_paths(self) -> None:
        for path in ("/rooted", "C:/drive", "folder/C:/escape", "folder\\escape", "../up"):
            with self.subTest(path=path), self.assertRaises(download.DownloadError):
                download.safe_member_name(path)


if __name__ == "__main__":
    unittest.main(verbosity=2)
