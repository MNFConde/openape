#!/usr/bin/env python3
"""检查 golden、MF4 与 ELF 夹具的固定路径集合和 SHA-256。

基线只在本文件的 LOCKED_SHA256 中维护。脚本不提供更新模式，也不改写夹具。
默认将差异 JSON 写到标准输出；可用 --report 同时保存为文件。发现缺失、额外、
变更、不可读取项或根目录异常时返回非零，保持 fail closed。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

SCHEMA_VERSION = 1
ROOT = Path(__file__).resolve().parent.parent
FIXTURE_DIR = "fixtures"
LOCKED_SUFFIXES = {".elf", ".mf4"}

# 相对项目根的固定基线；调整夹具时只能显式审阅后修改此表。
LOCKED_SHA256 = {
    "fixtures/a2l/axis-binding-golden.a2l": "6c938c964e412674812e22f5995f6622c971c2330d21a2a0066f0dd1394bca64",
    "fixtures/a2l/elf-export-golden.a2l": "dd90c4a3b7a42ce352b75aecd609ae7d16c2fa9f7899f1db4c0b46f92a373573",
    "fixtures/cdf/golden.import.json": "e0ddc827051b45f9fb8bb23f40b746ad4740798b34d149405c2450176a0e85d8",
    "fixtures/cdf/golden.names.toml": "8ed9a97795c71363e6b2f24f297fe5d6e77459f04eaee584579a24b85acd799a",
    "fixtures/config/axis-binding-golden.ir.json": "b8e10fb3e2a7db56101bad2e86fe57e74a5fdc0c6c1747ff485959639abdf461",
    "fixtures/config/axis-binding-golden.toml": "86b24e645dc7abf2b9a8c08c4c68cf2835061dddf9a5a16ea190cc86dc4460c5",
    "fixtures/elf/stripped.elf": "50a0939a4c8d1b3148ab431efc7c2dcbb92c52ca64e44ddc617bed47ee2b7b2f",
    "fixtures/elf/test.elf": "d769d95129396f937e2b8d6e7548e810461c7f68325044b934122911cc956e32",
    "fixtures/mf4/golden.minimal.mf4": "e8e44d30cb84757e7f64a553472e3827285d2cb24205d5dbf49c1a87cc578b27",
    "fixtures/mf4/legacy-3.8.mf4": "5ad99167dbcdc3b8b7a1e142df8090a129e6b18543b391a4356f646b54448484",
}


def is_locked_candidate(relative_path: Path) -> bool:
    """按固定命名规则选出需要锁定的夹具。"""
    return (
        "golden" in relative_path.as_posix().casefold()
        or relative_path.suffix.casefold() in LOCKED_SUFFIXES
    )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _difference(path: str, kind: str, **details: str) -> dict[str, str]:
    return {"kind": kind, "path": path, **details}


def check(root: Path = ROOT, expected: dict[str, str] | None = None) -> dict[str, object]:
    """检查项目 fixtures 并返回可序列化的 JSON 差异报告。"""
    locked = LOCKED_SHA256 if expected is None else expected
    fixture_root = root / FIXTURE_DIR
    actual: dict[str, str | None] = {}
    differences: list[dict[str, str]] = []

    if not fixture_root.is_dir():
        differences.append(
            _difference(
                FIXTURE_DIR,
                "error",
                reason="夹具目录不存在或不是目录",
            )
        )
    else:
        try:
            paths = sorted(fixture_root.rglob("*"), key=lambda path: path.as_posix())
        except OSError as error:
            paths = []
            differences.append(
                _difference(
                    FIXTURE_DIR,
                    "error",
                    reason=f"无法遍历夹具目录: {error}",
                )
            )

        for path in paths:
            relative = path.relative_to(fixture_root)
            if not is_locked_candidate(relative):
                continue
            key = path.relative_to(root).as_posix()
            if path.is_dir() and not path.is_symlink():
                continue
            if path.is_symlink() or not path.is_file():
                actual[key] = None
                differences.append(
                    _difference(key, "invalid", reason="不是普通文件")
                )
                continue
            try:
                actual[key] = sha256_file(path)
            except OSError as error:
                actual[key] = None
                differences.append(
                    _difference(key, "invalid", reason=f"无法读取: {error}")
                )

    for key in sorted(set(locked) | set(actual)):
        if key not in actual:
            differences.append(
                _difference(
                    key,
                    "missing",
                    expected_sha256=locked[key],
                )
            )
        elif actual[key] is None:
            continue
        elif key not in locked:
            differences.append(
                _difference(
                    key,
                    "unexpected",
                    actual_sha256=actual[key],
                )
            )
        elif actual[key] != locked[key]:
            differences.append(
                _difference(
                    key,
                    "changed",
                    expected_sha256=locked[key],
                    actual_sha256=actual[key],
                )
            )

    differences.sort(key=lambda item: (item["path"], item["kind"]))
    return {
        "schema_version": SCHEMA_VERSION,
        "ok": not differences,
        "scope": {
            "root": FIXTURE_DIR,
            "path_contains": "golden",
            "suffixes": sorted(LOCKED_SUFFIXES),
        },
        "expected_count": len(locked),
        "actual_count": len(actual),
        "differences": differences,
    }


def render(report: dict[str, object]) -> str:
    return json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="校验固定 golden/MF4/ELF 夹具基线")
    parser.add_argument(
        "--root",
        type=Path,
        default=ROOT,
        help="项目根目录（默认脚本所在仓库）",
    )
    parser.add_argument(
        "--report",
        type=Path,
        help="另将 JSON 差异报告保存到此文件",
    )
    parser.add_argument("--commit", help="CI 检出的完整提交号")
    args = parser.parse_args(argv)

    report = check(args.root)
    if args.commit is not None:
        if len(args.commit) != 40 or any(c not in "0123456789abcdef" for c in args.commit):
            parser.error("--commit 必须为完整的 40 位小写提交号")
        report["commit"] = args.commit
    rendered = render(report)
    sys.stdout.write(rendered)
    if args.report is not None:
        try:
            destination = args.report.resolve()
            if any(destination.is_relative_to((root / FIXTURE_DIR).resolve())
                   for root in (ROOT, args.root)):
                raise PermissionError("报告不能写入夹具目录")
            with args.report.open("x", encoding="utf-8") as output:
                output.write(rendered)
        except OSError as error:
            print(f"无法保存差异报告 {args.report}: {error}", file=sys.stderr)
            return 1
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
