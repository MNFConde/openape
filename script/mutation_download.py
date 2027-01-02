"""Install and verify a GitHub Actions artifact ZIP using only the standard library."""
from __future__ import annotations

import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import zipfile
from pathlib import Path, PurePosixPath
from typing import Any

REPOSITORY = "MNFConde/openape"
DEFAULT_MAX_ARCHIVE_BYTES = 64 * 1024 * 1024
DEFAULT_MAX_EXPANDED_BYTES = 128 * 1024 * 1024
MAX_ENTRIES = 10_000


class DownloadError(Exception):
    """An artifact failed validation or could not be installed safely."""


def gh_api(gh: str, endpoint: str) -> bytes:
    """Return raw stdout bytes; never route binary archive output through text."""
    try:
        completed = subprocess.run([gh, "api", endpoint], check=False,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except OSError as exc:
        raise DownloadError(f"cannot execute {gh}: {exc}") from exc
    if completed.returncode:
        detail = completed.stderr.decode("utf-8", errors="replace").strip()
        raise DownloadError(f"gh api failed for {endpoint} (exit {completed.returncode}): {detail}")
    if not isinstance(completed.stdout, bytes):
        raise DownloadError("gh stdout was not captured as bytes")
    return completed.stdout


def archive_digest(artifact: dict[str, Any]) -> str:
    digest = artifact.get("digest")
    if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise DownloadError(f"artifact {artifact.get('name')} has no valid SHA-256 digest")
    return digest.removeprefix("sha256:")


def artifact_size(artifact: dict[str, Any], limit: int) -> int:
    size = artifact.get("size_in_bytes")
    if type(size) is not int or size < 0:
        raise DownloadError(f"artifact {artifact.get('name')} has invalid size metadata")
    if size > limit:
        raise DownloadError(f"artifact {artifact.get('name')} exceeds the {limit}-byte archive limit")
    return size


def safe_member_name(name: str) -> str:
    if not name or "\\" in name or "\x00" in name:
        raise DownloadError(f"unsafe ZIP member path: {name!r}")
    path = PurePosixPath(name)
    if path.is_absolute() or ".." in path.parts:
        raise DownloadError(f"unsafe ZIP member path: {name!r}")
    if any(re.match(r"^[A-Za-z]:", part) for part in path.parts):
        raise DownloadError(f"unsafe ZIP drive path: {name!r}")
    return path.as_posix()


def inspect_zip(raw: bytes, expanded_limit: int) -> tuple[zipfile.ZipFile, list[tuple[zipfile.ZipInfo, str]]]:
    try:
        archive = zipfile.ZipFile(io.BytesIO(raw), "r")
        infos = archive.infolist()
    except (zipfile.BadZipFile, OSError) as exc:
        raise DownloadError(f"download is not a valid ZIP archive: {exc}") from exc
    if len(infos) > MAX_ENTRIES:
        archive.close()
        raise DownloadError(f"ZIP has more than {MAX_ENTRIES} entries")
    try:
        seen: set[str] = set()
        total = 0
        checked = []
        for info in infos:
            name = safe_member_name(info.filename.rstrip("/"))
            if name in seen:
                raise DownloadError(f"duplicate ZIP member: {name}")
            seen.add(name)
            mode = (info.external_attr >> 16) & 0xFFFF
            if mode and (mode & 0o170000) == 0o120000:
                raise DownloadError(f"ZIP symlink is not allowed: {name}")
            if info.file_size < 0:
                raise DownloadError(f"invalid uncompressed size for {name}")
            total += 0 if info.is_dir() else info.file_size
            if total > expanded_limit:
                raise DownloadError(f"ZIP exceeds the {expanded_limit}-byte expanded limit")
            checked.append((info, name))
        return archive, checked
    except Exception:
        archive.close()
        raise


def verified_existing_state(destination: Path, run_sha: str, shard: int) -> dict[str, Any] | None:
    marker = destination / ".download-verified.json"
    if destination.is_symlink() or not destination.is_dir() or not marker.is_file():
        return None
    try:
        state = json.loads(marker.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(state, dict) or (
        state.get("run_sha") != run_sha
        or state.get("shard") != shard
        or state.get("artifact_name") != f"p10-mutation-{run_sha}-shard-{shard}"
        or type(state.get("artifact_id")) is not int
        or not isinstance(state.get("digest"), str)
        or type(state.get("size_in_bytes")) is not int
        or not isinstance(state.get("files"), dict)
    ):
        return None
    expected = set(state["files"])
    if any(not isinstance(name, str) or not isinstance(digest, str)
           for name, digest in state["files"].items()):
        return None
    actual: set[str] = set()
    for path in destination.rglob("*"):
        relative = path.relative_to(destination).as_posix()
        if relative == marker.name:
            continue
        if path.is_symlink():
            return None
        if path.is_dir():
            continue
        if not path.is_file():
            return None
        actual.add(relative)
        try:
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
        except OSError:
            return None
        if state["files"].get(relative) != digest:
            return None
    return state if actual == expected else None


def verify_existing(destination: Path, artifact: dict[str, Any], run_sha: str, shard: int) -> bool:
    state = verified_existing_state(destination, run_sha, shard)
    return bool(
        state
        and state.get("artifact_id") == artifact.get("id")
        and state.get("artifact_name") == artifact.get("name")
        and state.get("digest") == artifact.get("digest")
        and state.get("size_in_bytes") == artifact.get("size_in_bytes")
    )


def install_artifact(gh: str, artifact: dict[str, Any], run_sha: str, shard: int,
                     artifacts_root: Path, archive_limit: int,
                     expanded_limit: int) -> str:
    if (not re.fullmatch(r"[0-9a-f]{40}", run_sha) or type(shard) is not int or shard < 0
            or type(archive_limit) is not int or archive_limit <= 0
            or type(expanded_limit) is not int or expanded_limit <= 0
            or type(artifact.get("id")) is not int or artifact["id"] <= 0
            or artifact.get("name") != f"p10-mutation-{run_sha}-shard-{shard}"):
        raise DownloadError("invalid artifact identity or size limits")
    expected_digest = archive_digest(artifact)
    expected_size = artifact_size(artifact, archive_limit)
    destination = artifacts_root / str(shard)
    if verify_existing(destination, artifact, run_sha, shard):
        return "skipped-verified"
    previous_state = verified_existing_state(destination, run_sha, shard)
    if destination.exists() and previous_state is None:
        raise DownloadError(f"destination exists without a matching verified marker: {destination}")

    raw = gh_api(gh, f"repos/{REPOSITORY}/actions/artifacts/{artifact['id']}/zip")
    if len(raw) > archive_limit:
        raise DownloadError(f"downloaded artifact {artifact.get('name')} exceeds archive size limit")
    if len(raw) != expected_size:
        raise DownloadError(
            f"artifact size mismatch for {artifact.get('name')}: API={expected_size}, downloaded={len(raw)}"
        )
    if hashlib.sha256(raw).hexdigest() != expected_digest:
        raise DownloadError(f"artifact digest mismatch for {artifact.get('name')}")

    archive, checked = inspect_zip(raw, expanded_limit)
    artifacts_root.mkdir(parents=True, exist_ok=True)
    temp_path = Path(tempfile.mkdtemp(prefix=f".{shard}.partial-", dir=artifacts_root))
    file_hashes: dict[str, str] = {}
    expanded_written = 0
    try:
        for info, relative in checked:
            target = temp_path.joinpath(*PurePosixPath(relative).parts)
            if info.is_dir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            digest = hashlib.sha256()
            written = 0
            with archive.open(info, "r") as source, target.open("xb") as sink:
                while True:
                    chunk = source.read(1024 * 1024)
                    if not chunk:
                        break
                    written += len(chunk)
                    expanded_written += len(chunk)
                    if written > info.file_size or expanded_written > expanded_limit:
                        raise DownloadError(f"ZIP member expanded beyond its declared size: {relative}")
                    digest.update(chunk)
                    sink.write(chunk)
            if written != info.file_size:
                raise DownloadError(f"ZIP member size mismatch: {relative}")
            file_hashes[relative] = digest.hexdigest()
        state = {"artifact_id": artifact["id"], "artifact_name": artifact["name"],
                 "digest": artifact["digest"], "files": file_hashes, "run_sha": run_sha,
                 "shard": shard, "size_in_bytes": expected_size}
        (temp_path / ".download-verified.json").write_text(
            json.dumps(state, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
        if previous_state is None:
            temp_path.rename(destination)
        else:
            backup_path = Path(tempfile.mkdtemp(prefix=f".{shard}.replaced-", dir=artifacts_root))
            backup_path.rmdir()
            destination.rename(backup_path)
            try:
                temp_path.rename(destination)
            except OSError:
                backup_path.rename(destination)
                raise
            shutil.rmtree(backup_path)
    except (OSError, zipfile.BadZipFile) as exc:
        raise DownloadError(f"cannot extract artifact {artifact.get('name')}: {exc}") from exc
    finally:
        archive.close()
        if temp_path.exists():
            shutil.rmtree(temp_path, ignore_errors=True)
    return "downloaded"
