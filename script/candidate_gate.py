#!/usr/bin/env python3
"""M8-06 候选准入汇总。

候选清单通过路径或对象引用现有报告。``regression_reports`` 使用
regression.py 的逐场景报告，``golden_report`` 使用 check_golden.py 的报告。
``checks`` 必须包含 long-test、installation 和 desktop。前两项分别指向
Linux、Windows 报告，desktop 指向 Windows 自动化报告。每份 candidate-check
报告都必须携带匹配的 ``check``、提交号、平台和实际 ``evidence``；服务端
专用指标在下方逐项复核，不能用单个 ``status: passed`` 代替。

发现缺报告、失败、提交不一致、证据不足、指标不合格或包校验失败时，
输出 ``eligible_for_m10=false`` 并返回 1。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import sys
from pathlib import Path
from typing import Any, Sequence

import check_golden
import diagnostics
import package_release
import regression

SCHEMA_VERSION = 1
PLATFORMS = ("linux", "windows")
CHECK_PLATFORMS = {
    "long-test": PLATFORMS,
    "installation": PLATFORMS,
    "desktop": ("windows",),
}
DESKTOP_ALIASES = ("desktop", "desktop-automation", "desktop-smoke")
MIN_DURATION_SECONDS = 8 * 60 * 60
MIN_RECONNECTS = 100
REQUIRED_JOBS = frozenset({
    "docs", "lint", "test", "golden", "frontend", "audit", "gui-spike",
    "regression", "regression-summary", "endurance", "candidate-desktop",
})
HEX = set("0123456789abcdef")


def _failure(code: str, message: str, **details: object) -> dict[str, object]:
    return {"code": code, "message": message, **details}


def _sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def _path(value: Path | str, base: Path) -> Path:
    path = Path(value)
    return path if path.is_absolute() else base / path


def _load_json(value: object, base: Path, label: str) -> tuple[object | None, dict[str, object] | None]:
    if not isinstance(value, str):
        return value, None
    path = _path(value, base)
    if not path.is_file():
        return None, _failure("missing_report", f"{label} 缺失：{path}", report=label)
    try:
        return json.loads(path.read_text(encoding="utf-8")), None
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        return None, _failure("invalid_report", f"无法读取 {label} {path}：{error}", report=label)


def _resource_series_passes(rows):
    if not isinstance(rows, list) or len(rows) < MIN_DURATION_SECONDS // 30:
        return False
    previous = -1
    baseline = {}
    for row in rows:
        if not isinstance(row, dict):
            return False
        elapsed = row.get("elapsed_seconds")
        if not _number(elapsed) or elapsed <= previous or elapsed - previous > 60:
            return False
        previous = elapsed
        if row.get("phase") == "done":
            continue
        for role in ("daemon", "test"):
            values = row.get(role)
            if not isinstance(values, dict):
                return False
            for key, limit in (("rss_bytes", 128 * 1024**2), ("handles", 8)):
                value = values.get(key)
                if not _non_negative_int(value) or not value:
                    return False
                if value - baseline.setdefault((role, key), value) > limit:
                    return False
    return bool(baseline) and previous >= MIN_DURATION_SECONDS - 30


def _verified_evidence(name, report, base, manifest_hashes):
    items = report.get("evidence")
    if not isinstance(items, list) or not items or not all(isinstance(x, dict) for x in items):
        return False
    if name == "installation":
        return any(
            x.get("kind") == "local-smoke" and x.get("commit") == report.get("commit")
            and x.get("platform") == report.get("platform")
            and x.get("demo") == x.get("replay") == "passed"
            and x.get("isolated_uninstall_preserved_data") is True for x in items
        ) and any(x.get("kind") == "package-manifest"
                  and x.get("sha256") == report.get("manifest_sha256") for x in items)
    seen = set()
    try:
        for entry in items:
            path = (base / entry["report"]).resolve()
            if not path.is_relative_to(base.resolve()) or not path.is_file() or not path.stat().st_size:
                return False
            if entry["sha256"] != _sha256(path):
                return False
            if name == "desktop":
                if report.get("manifest_sha256") != manifest_hashes.get("windows"):
                    return False
                if path.suffix == ".log" and "Result=PASS" in path.read_text(encoding="utf-8"):
                    seen.add("log")
                if path.name.endswith(".workspace-offline.png") and path.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"):
                    seen.add("offline")
            else:
                data = json.loads(path.read_text(encoding="utf-8"))
                if not isinstance(data, dict) or data.get("status") != "passed":
                    return False
                if any(data.get(k) != report.get(k) for k in ("commit", "platform")):
                    return False
                if data.get("kind") == "stability-soak" and data.get("mode") == "threshold":
                    if not all(data.get(k) == report.get(k) for k in
                               ("duration_seconds", "resource_passed", "reopened", "dropped")):
                        return False
                    if (data.get("manifest_sha256") != manifest_hashes.get(report.get("platform"))
                            or data.get("daemon_child_verified") is not True
                            or data.get("daemon_identity_consistent") is not True
                            or data.get("daemon_leftover") is not False
                            or data.get("thresholds") != {"max_rss_growth_bytes": 128 * 1024**2, "max_handle_growth": 8}
                            or not _resource_series_passes(data.get("resource_samples"))):
                        return False
                    seen.add("soak")
                if data.get("kind") == "reconnect" and data.get("reconnects") == report.get("reconnects"):
                    if (data.get("test") != "one_hundred_demo_reconnects_close_the_previous_stream"
                            or "1 passed; 0 failed" not in str(data.get("output", ""))):
                        return False
                    seen.add("reconnect")
    except (OSError, KeyError, TypeError, ValueError, RuntimeError):
        return False
    return seen == ({"log", "offline"} if name == "desktop" else {"soak", "reconnect"})


def _number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def _non_negative_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def _first(report: dict[str, object], *names: str) -> object | None:
    for name in names:
        if name in report:
            return report[name]
    return None


def _regression_reports(value: object, base: Path) -> tuple[list[object], list[dict[str, object]]]:
    loaded: list[object] = []
    failures: list[dict[str, object]] = []
    directories: list[Path] = []
    files: list[Path] = []
    if not isinstance(value, list) or not value:
        return [], [_failure("missing_regression", "缺少回归报告路径或对象", report="regression")]
    for index, item in enumerate(value, 1):
        if isinstance(item, dict):
            loaded.append(item)
        elif isinstance(item, str):
            path = _path(item, base)
            (directories if path.is_dir() else files).append(path)
        else:
            failures.append(
                _failure("invalid_report", f"第 {index} 个回归报告引用不是路径或对象", report="regression")
            )
    reports, load_failures = regression.load_reports(directories, files)
    return [*loaded, *reports], [*failures, *load_failures]


def _golden(
    value: object,
    base: Path,
    commit: str,
) -> tuple[dict[str, object] | None, list[dict[str, object]]]:
    report, failure = _load_json(value, base, "golden")
    if failure is not None:
        return None, [failure]
    if not isinstance(report, dict):
        return None, [_failure("invalid_report", "golden 报告顶层必须是对象", report="golden")]
    failures: list[dict[str, object]] = []
    if report.get("schema_version") != SCHEMA_VERSION:
        failures.append(_failure("invalid_report", "golden 报告版本不受支持", report="golden"))
    golden_commit = report.get("commit")
    if not isinstance(golden_commit, str) or not golden_commit.strip():
        failures.append(_failure("missing_commit", "golden 报告缺少 commit", report="golden"))
    elif commit and golden_commit.strip() != commit:
        failures.append(
            _failure(
                "commit_mismatch",
                f"golden 报告提交 {golden_commit!r} 与候选 {commit!r} 不一致",
                report="golden",
            )
        )
    differences = report.get("differences")
    expected = report.get("expected_count")
    actual = report.get("actual_count")
    if report.get("ok") is not True or differences != []:
        failures.append(_failure("golden_failed", "golden 基线存在差异或未通过", report="golden"))
    if (
        not _non_negative_int(expected)
        or not _non_negative_int(actual)
        or expected != len(check_golden.LOCKED_SHA256)
        or actual != expected
    ):
        failures.append(_failure("invalid_report", "golden 数量缺失或不一致", report="golden"))
    if not isinstance(differences, list):
        failures.append(_failure("invalid_report", "golden differences 必须是列表", report="golden"))
    return {
        "status": "passed" if not failures else "failed",
        "commit": golden_commit.strip() if isinstance(golden_commit, str) else None,
        "expected_count": expected,
        "actual_count": actual,
    }, failures


def _fact_list(
    manifest: dict[str, object],
    key: str,
    base: Path,
) -> tuple[list[object], list[dict[str, object]]]:
    if key not in manifest:
        return [], [_failure(f"missing_{key}", f"候选清单缺少 {key}", report=key)]
    value, failure = _load_json(manifest[key], base, key)
    if failure is not None:
        return [], [failure]
    if isinstance(value, dict) and key in value:
        value = value[key]
    if not isinstance(value, list):
        return [], [_failure("invalid_report", f"{key} 必须是列表", report=key)]
    if key == "m10_checklist" and not value:
        return [], [_failure("missing_m10_checklist", "M10 清单不能为空", report=key)]
    return value, []


def _packages(
    value: object,
    base: Path,
    commit: str,
) -> tuple[
    list[dict[str, object]],
    list[dict[str, object]],
    dict[str, str],
    list[dict[str, object]],
]:
    packages: list[dict[str, object]] = []
    artifacts: list[dict[str, object]] = []
    manifest_hashes: dict[str, str] = {}
    failures: list[dict[str, object]] = []
    if not isinstance(value, dict):
        return [], [], {}, [_failure("missing_artifact", "候选清单缺少 packages", report="packages")]
    for platform in PLATFORMS:
        raw = value.get(platform)
        if not isinstance(raw, str):
            failures.append(
                _failure("missing_artifact", f"缺少 {platform} 候选包", platform=platform)
            )
            continue
        path = _path(raw, base)
        try:
            root = package_release.verify_package(path, platform, smoke=False)
        except (OSError, ValueError) as error:
            failures.append(
                _failure(
                    "invalid_artifact",
                    f"{platform} 候选包无效：{error}",
                    platform=platform,
                )
            )
            continue
        package_commit = (root / "COMMIT").read_text(encoding="utf-8").strip()
        if package_commit != commit:
            failures.append(
                _failure(
                    "commit_mismatch",
                    f"{platform} 包提交 {package_commit} 与候选 {commit} 不一致",
                    platform=platform,
                )
            )
        manifest = root / "SHA256SUMS"
        checksums: list[dict[str, object]] = []
        for line in manifest.read_text(encoding="utf-8").splitlines():
            digest, relative = line.split("  ", 1)
            checksums.append({"name": relative, "sha256": digest})
            artifacts.append({"platform": platform, "name": relative, "sha256": digest})
        digest = _sha256(manifest)
        manifest_hashes[platform] = digest
        packages.append(
            {
                "platform": platform,
                "commit": package_commit,
                "manifest_sha256": digest,
                "files": checksums,
            }
        )
    return packages, artifacts, manifest_hashes, failures


def _installation_fields(
    name: str,
    platform: str,
    report: dict[str, object],
    manifest_hashes: dict[str, str],
) -> list[dict[str, object]]:
    failures: list[dict[str, object]] = []
    digest = _first(report, "manifest_sha256", "sha256sums_sha256")
    valid_digest = (
        isinstance(digest, str)
        and len(digest) == 64
        and set(digest.lower()) <= HEX
    )
    if not valid_digest:
        failures.append(
            _failure(
                "invalid_manifest_sha256",
                f"{name}/{platform} 缺少有效的 SHA256SUMS 校验值",
                check=name,
                platform=platform,
            )
        )
    elif platform in manifest_hashes and digest.lower() != manifest_hashes[platform]:
        failures.append(
            _failure(
                "manifest_sha256_mismatch",
                f"{name}/{platform} 清单 SHA-256 与候选包不一致",
                check=name,
                platform=platform,
            )
        )
    release_type = _first(report, "release_type", "release_kind", "build_type")
    if release_type != "release":
        failures.append(
            _failure(
                "invalid_release_type",
                f"{name}/{platform} 必须是 release 类型",
                check=name,
                platform=platform,
            )
        )
    installed = _first(report, "installed", "install_passed")
    preserved = _first(
        report,
        "uninstall_preserved_data",
        "uninstall_preserves_data",
        "data_preserved_on_uninstall",
        "uninstall_data_preserved",
    )
    if installed is not True or preserved is not True:
        failures.append(
            _failure(
                "missing_installation_evidence",
                f"{name}/{platform} 缺少安装或卸载保留数据证据",
                check=name,
                platform=platform,
            )
        )
    return failures


def _long_test_fields(
    name: str,
    platform: str,
    report: dict[str, object],
) -> list[dict[str, object]]:
    failures: list[dict[str, object]] = []
    duration = report.get("duration_seconds")
    if not _number(duration) or duration < MIN_DURATION_SECONDS:
        failures.append(
            _failure(
                "long_test_duration",
                f"{name}/{platform} duration_seconds 必须 >= {MIN_DURATION_SECONDS}",
                check=name,
                platform=platform,
            )
        )
    reconnects = report.get("reconnects")
    if not _non_negative_int(reconnects) or reconnects < MIN_RECONNECTS:
        failures.append(
            _failure(
                "long_test_reconnects",
                f"{name}/{platform} reconnects 必须 >= {MIN_RECONNECTS}",
                check=name,
                platform=platform,
            )
        )
    dropped = report.get("dropped")
    if not _number(dropped) or dropped != 0:
        failures.append(
            _failure(
                "long_test_dropped",
                f"{name}/{platform} dropped 必须为 0",
                check=name,
                platform=platform,
            )
        )
    if report.get("resource_passed") is not True:
        failures.append(
            _failure(
                "long_test_resource",
                f"{name}/{platform} resource_passed 必须为 true",
                check=name,
                platform=platform,
            )
        )
    if report.get("reopened") is not True:
        failures.append(
            _failure(
                "long_test_reopened",
                f"{name}/{platform} reopened 必须为 true",
                check=name,
                platform=platform,
            )
        )
    return failures


def _check_report(
    expected_name: str,
    value: object,
    base: Path,
    commit: str,
    manifest_hashes: dict[str, str],
) -> tuple[dict[str, object] | None, list[dict[str, object]]]:
    report, failure = _load_json(value, base, f"check:{expected_name}")
    if failure is not None:
        return None, [failure]
    if not isinstance(report, dict):
        return None, [_failure("invalid_report", f"{expected_name} 报告顶层必须是对象")]
    failures: list[dict[str, object]] = []
    if report.get("schema_version") != SCHEMA_VERSION:
        failures.append(
            _failure("invalid_report", f"{expected_name} 报告版本不受支持", check=expected_name)
        )
    if report.get("kind") != "candidate-check":
        failures.append(
            _failure(
                "invalid_report",
                f"{expected_name} 报告不是 candidate-check",
                check=expected_name,
            )
        )
    declared = report.get("check")
    if declared != expected_name:
        failures.append(
            _failure(
                "check_mismatch",
                f"清单要求 {expected_name!r}，报告声明为 {declared!r}",
                expected=expected_name,
                actual=declared,
            )
        )
    if report.get("commit") != commit:
        failures.append(
            _failure(
                "commit_mismatch",
                f"{expected_name} 报告提交 {report.get('commit')!r} 与候选 {commit} 不一致",
                check=expected_name,
            )
        )
    platform = report.get("platform")
    if platform not in PLATFORMS:
        failures.append(
            _failure(
                "invalid_platform",
                f"{expected_name} 缺少有效 platform",
                check=expected_name,
                platform=platform,
            )
        )
    status = report.get("status")
    if status != "passed":
        failures.append(
            _failure(
                f"{expected_name}_failed",
                f"{expected_name} 未通过：{status!r}",
                check=expected_name,
                platform=platform,
            )
        )
    requirement = report.get("requirement")
    if not isinstance(requirement, str) or not requirement.strip():
        failures.append(
            _failure(
                "invalid_report",
                f"{expected_name} 缺少 requirement",
                check=expected_name,
                platform=platform,
            )
        )
        requirement = None
    else:
        requirement = requirement.strip()
    evidence = report.get("evidence")
    if not _verified_evidence(expected_name, report, base, manifest_hashes):
        failures.append(
            _failure(
                "missing_evidence",
                f"{expected_name}/{platform} 只有状态声明，没有实际证据",
                check=expected_name,
                platform=platform,
            )
        )
    if expected_name == "long-test" and platform in PLATFORMS:
        failures.extend(_long_test_fields(expected_name, platform, report))
    elif expected_name == "installation" and platform in PLATFORMS:
        failures.extend(_installation_fields(expected_name, platform, report, manifest_hashes))
    if evidence is None and expected_name == "installation":
        evidence = {
            "install": report.get("install_evidence"),
            "uninstall": report.get("uninstall_evidence"),
        }
    normalized = {
        "name": expected_name,
        "check": declared,
        "commit": report.get("commit"),
        "platform": platform,
        "status": "passed" if status == "passed" and not failures else "failed",
        "requirement": requirement,
        "evidence": evidence,
    }
    return normalized, failures


def _check_entries(value: object) -> tuple[list[tuple[str | None, object]], list[dict[str, object]]]:
    if isinstance(value, dict) and value and set(value) <= set(PLATFORMS):
        return list(value.items()), []
    if isinstance(value, list):
        return [(None, item) for item in value], []
    return [(None, value)], []


def _check_group(
    expected_name: str,
    output_name: str,
    value: object,
    base: Path,
    commit: str,
    manifest_hashes: dict[str, str],
) -> tuple[dict[str, object], list[dict[str, object]]]:
    failures: list[dict[str, object]] = []
    entries, entry_failures = _check_entries(value)
    failures.extend(entry_failures)
    reports: list[dict[str, object]] = []
    seen: set[str] = set()
    for expected_platform, item in entries:
        report, report_failures = _check_report(
            expected_name,
            item,
            base,
            commit,
            manifest_hashes,
        )
        failures.extend(report_failures)
        if report is None:
            continue
        platform = report.get("platform")
        if expected_platform is not None and platform != expected_platform:
            failures.append(
                _failure(
                    "platform_mismatch",
                    f"{expected_name} 映射平台 {expected_platform!r} 与报告 {platform!r} 不一致",
                    check=expected_name,
                )
            )
        if isinstance(platform, str) and platform in PLATFORMS:
            if platform in seen:
                failures.append(
                    _failure(
                        "duplicate_platform",
                        f"{expected_name} 重复提供 {platform} 报告",
                        check=expected_name,
                        platform=platform,
                    )
                )
            seen.add(platform)
        reports.append(report)
    for platform in CHECK_PLATFORMS[expected_name]:
        if platform not in seen:
            failures.append(
                _failure(
                    "missing_platform",
                    f"{output_name} 缺少 {platform} 报告",
                    check=output_name,
                    platform=platform,
                )
            )
    group = {
        "name": output_name,
        "source_check": expected_name,
        "status": "passed" if not failures and reports else "failed",
        "platforms": sorted(seen),
        "reports": reports,
    }
    return group, failures


def _coverage(
    regression_summary: dict[str, object] | None,
    golden: dict[str, object] | None,
    checks: list[dict[str, object]],
) -> list[dict[str, object]]:
    grouped: dict[str, list[dict[str, object]]] = {}
    if regression_summary is not None:
        for row in regression_summary.get("scenarios", []):
            requirement = str(row.get("requirement", "")).strip()
            if requirement:
                grouped.setdefault(requirement, []).append(
                    {
                        "source": "regression",
                        "platform": row.get("platform"),
                        "scenario": row.get("scenario"),
                        "status": row.get("status"),
                    }
                )
    if golden is not None:
        grouped.setdefault("M8-04", []).append(
            {
                "source": "golden",
                "platform": "linux",
                "status": golden["status"],
            }
        )
    for check in checks:
        for report in check.get("reports", []):
            requirement = str(report.get("requirement") or "").strip()
            if requirement:
                grouped.setdefault(requirement, []).append(
                    {
                        "source": "check",
                        "check": check["name"],
                        "platform": report.get("platform"),
                        "status": report.get("status"),
                    }
                )
    result = []
    for requirement, evidence in sorted(grouped.items()):
        covered = bool(evidence) and all(item.get("status") == "passed" for item in evidence)
        result.append(
            {
                "requirement": requirement,
                "status": "covered" if covered else "incomplete",
                "evidence": evidence,
            }
        )
    return result


def _desktop_source_name(raw_checks: dict[str, object]) -> str | None:
    for name in DESKTOP_ALIASES:
        if name in raw_checks:
            return name
    return None


def evaluate(
    manifest: object,
    *,
    base_dir: Path | str | None = None,
    expected_commit: str | None = None,
) -> tuple[dict[str, object], int]:
    """核对候选清单并返回可入档的汇总报告。"""

    base = Path(base_dir) if base_dir is not None else Path.cwd()
    failures: list[dict[str, object]] = []
    if not isinstance(manifest, dict):
        failures.append(_failure("invalid_report", "候选清单顶层必须是对象"))
        return _empty_report(None, failures), 1
    if manifest.get("schema_version") != SCHEMA_VERSION:
        failures.append(_failure("invalid_report", "候选清单 schema_version 不受支持"))
    if manifest.get("kind") != "candidate-manifest":
        failures.append(_failure("invalid_report", "候选清单 kind 必须是 candidate-manifest"))
    jobs = manifest.get("jobs")
    if not isinstance(jobs, dict):
        jobs = {}
    # 本机准入只替代专用 runner 的调度结果。两端原包、长测、桌面附件仍走同一组校验。
    local = manifest.get("execution") == "local-dual"
    substitutes = {"endurance", "candidate-desktop"} if local else set()
    missing = sorted(name for name in REQUIRED_JOBS if jobs.get(name) != "success"
                     and not (name in substitutes and jobs.get(name, "skipped") == "skipped"))
    if local and (not expected_commit or len(expected_commit) != 40
                  or not set(expected_commit) <= HEX):
        failures.append(_failure("local_commit", "本机准入必须指定完整受测 SHA"))
    if missing:
        failures.append(_failure("required_jobs", "必跑 CI 作业缺失或未通过", jobs=missing))
    commit = manifest.get("commit")
    if not isinstance(commit, str) or not commit.strip():
        failures.append(_failure("missing_commit", "候选清单缺少 commit"))
        commit = ""
    else:
        commit = commit.strip()
    if expected_commit and commit != expected_commit:
        failures.append(
            _failure(
                "commit_mismatch",
                f"候选提交 {commit!r} 与期望 {expected_commit!r} 不一致",
            )
        )

    packages, artifacts, manifest_hashes, package_failures = _packages(
        manifest.get("packages"), base, commit
    )
    failures.extend(package_failures)
    diagnostics_counts = {}
    for platform in PLATFORMS:
        try:
            diagnostics_counts[platform] = diagnostics.verify(
                base, platform, commit, manifest_hashes[platform])
        except (OSError, ValueError, KeyError, OverflowError) as error:
            failures.append(_failure("invalid_diagnostics", f"{platform} 诊断证据无效 {error}",
                                     platform=platform))

    regression_reports, regression_load_failures = _regression_reports(
        manifest.get("regression_reports"), base
    )
    regression_summary, _ = regression.aggregate_reports(
        regression_reports,
        PLATFORMS,
        expected_commit=commit or None,
        input_failures=regression_load_failures,
    )
    failures.extend(regression_summary["failures"])

    golden, golden_failures = _golden(manifest.get("golden_report"), base, commit)
    failures.extend(golden_failures)

    checks: list[dict[str, object]] = []
    raw_checks = manifest.get("checks")
    if not isinstance(raw_checks, dict):
        failures.append(_failure("missing_check", "候选清单缺少 checks", report="checks"))
        raw_checks = {}
    sources: dict[str, str | None] = {
        "long-test": "long-test" if "long-test" in raw_checks else None,
        "installation": "installation" if "installation" in raw_checks else None,
        "desktop": _desktop_source_name(raw_checks),
    }
    for output_name, expected_name in sources.items():
        if expected_name is None:
            failures.append(
                _failure("missing_check", f"缺少 {output_name} 自动化报告", report=output_name)
            )
            checks.append(
                {
                    "name": output_name,
                    "source_check": output_name,
                    "status": "failed",
                    "platforms": [],
                    "reports": [],
                }
            )
            continue
        group, check_failures = _check_group(
            expected_name,
            output_name,
            raw_checks[expected_name],
            base,
            commit,
            manifest_hashes,
        )
        failures.extend(check_failures)
        checks.append(group)

    limitations, limitation_failures = _fact_list(manifest, "known_limitations", base)
    checklist, checklist_failures = _fact_list(manifest, "m10_checklist", base)
    failures.extend(limitation_failures)
    failures.extend(checklist_failures)

    coverage = _coverage(regression_summary, golden, checks)
    if not coverage:
        failures.append(_failure("missing_requirement_coverage", "没有可汇总的需求覆盖"))
    if any(item["status"] != "covered" for item in coverage):
        failures.append(_failure("incomplete_requirement_coverage", "需求覆盖存在未通过项"))

    status = "passed" if not failures else "failed"
    report = {
        "schema_version": SCHEMA_VERSION,
        "kind": "candidate-summary",
        "status": status,
        "eligible_for_m10": status == "passed",
        "diagnostic_cases": diagnostics_counts,
        "commit": commit or None,
        "jobs": jobs,
        "execution": "local-dual" if local else "hosted",
        "checks": {
            "regression": {
                "status": regression_summary["status"],
                "case_count": regression_summary["case_count"],
                "counts": regression_summary["counts"],
            },
            "golden": golden,
            **{check["name"]: check for check in checks},
        },
        "requirements": coverage,
        "packages": packages,
        "artifacts": artifacts,
        "known_limitations": limitations,
        "m10_checklist": checklist,
        "failures": failures,
    }
    return report, 0 if status == "passed" else 1


def _empty_report(commit: object, failures: list[dict[str, object]]) -> dict[str, object]:
    return {
        "schema_version": SCHEMA_VERSION,
        "kind": "candidate-summary",
        "status": "failed",
        "eligible_for_m10": False,
        "commit": commit,
        "checks": {},
        "requirements": [],
        "packages": [],
        "artifacts": [],
        "known_limitations": [],
        "m10_checklist": [],
        "failures": failures,
    }


def _emit(report: dict[str, object], output: Path | None) -> None:
    rendered = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if output is not None:
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(rendered, encoding="utf-8")
    sys.stdout.write(rendered)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True, help="候选清单 JSON")
    parser.add_argument("--expected-commit", help="要求候选清单来自该提交")
    parser.add_argument("--output", type=Path, help="同时保存汇总 JSON")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        report = _empty_report(
            None,
            [
                _failure(
                    "invalid_report",
                    f"无法读取候选清单 {args.manifest}：{error}",
                    report="manifest",
                )
            ],
        )
        _emit(report, args.output)
        return 1
    report, exit_code = evaluate(
        manifest,
        base_dir=args.manifest.parent,
        expected_commit=args.expected_commit,
    )
    try:
        _emit(report, args.output)
    except OSError as error:
        print(f"错误：写入汇总失败：{error}", file=sys.stderr)
        return 2
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
