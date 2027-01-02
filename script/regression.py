#!/usr/bin/env python3
"""M5-36 统一回归入口。

场景清单只在本文件维护，本地与 GitHub Actions 通过同一份矩阵列出必跑项。
每个场景生成独立 JSON 报告，汇总阶段按平台核对缺失报告、失败日志、零执行
和跳过原因。脚本只依赖 Python 标准库。
"""

from __future__ import annotations

import argparse
import p10_guard
import json
import os
import platform as platform_lib
import re
import shlex
import subprocess
import sys
import time
from collections.abc import Iterable, Sequence
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REPORT_ROOT = ROOT / "tmp" / "regression"
SCHEMA_VERSION = 1
SUMMARY_FILENAME = "_summary.json"
PLATFORMS = ("linux", "windows")
STATUSES = ("passed", "failed", "skipped", "zero_executed")

ANSI_ESCAPE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
CARGO_RESULT = re.compile(
    r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
    re.MULTILINE,
)
CARGO_IGNORED = re.compile(r"^test .+ \.\.\. ignored(?:, (.*))?$", re.MULTILINE)
UNITTEST_RAN = re.compile(r"^Ran (\d+) tests? in ", re.MULTILINE)
UNITTEST_RESULT = re.compile(r"^(OK|FAILED)(?: \(([^)]*)\))?\s*$", re.MULTILINE)


@dataclass(frozen=True)
class CommandSpec:
    argv: tuple[str, ...]
    cwd: str = "."


@dataclass(frozen=True)
class Scenario:
    id: str
    requirement: str
    description: str
    required_on: tuple[str, ...]
    commands: tuple[CommandSpec, ...]
    case_mode: str = "tests"
    timeout_seconds: int = 1800


def _cmd(*argv: str, cwd: str = ".") -> CommandSpec:
    return CommandSpec(tuple(argv), cwd)


def _cargo_test(*args: str) -> CommandSpec:
    return _cmd("cargo", "test", "--locked", *args)


SCENARIOS: tuple[Scenario, ...] = (
    Scenario(
        id="protocol",
        requirement="M5-37 两端共跑 · 协议",
        description="协议契约、帧编解码与 XCP master 测试",
        required_on=("linux", "windows"),
        commands=(
            _cargo_test(
                "-p",
                "openape-proto",
                "-p",
                "openape-xcp-proto",
                "--",
                "--nocapture",
            ),
            _cargo_test(
                "-p",
                "openape-xcp",
                "--lib",
                "--test",
                "can_master",
                "--test",
                "eth_framing",
                "--",
                "--nocapture",
            ),
        ),
    ),
    Scenario(
        id="file-formats",
        requirement="M5-37 两端共跑 · 文件格式",
        description="A2L、DBC、ELF、CDF、MF4 与回放格式测试",
        required_on=("linux", "windows"),
        commands=(
            _cargo_test(
                "-p",
                "openape-format-a2l",
                "-p",
                "openape-format-dbc",
                "-p",
                "openape-format-elf",
                "-p",
                "openape-format-cdf",
                "-p",
                "openape-format-mf4",
                "-p",
                "openape-bus-replay",
                "--",
                "--nocapture",
            ),
        ),
    ),
    Scenario(
        id="udp-loopback",
        requirement="M5-37 两端共跑 · UDP 回环",
        description="模拟 ECU 确定性场景与 XCP-on-UDP 回环测试",
        required_on=("linux", "windows"),
        commands=(
            _cargo_test(
                "-p",
                "openape-sim-ecu",
                "--lib",
                "--test",
                "udp_eth",
                "--test",
                "deterministic_scenarios",
                "--",
                "--nocapture",
            ),
        ),
    ),
    Scenario(
        id="device-lock",
        requirement="M5-37 两端共跑 · 设备锁",
        description="进程级设备锁与探测清理测试",
        required_on=("linux", "windows"),
        commands=(
            _cargo_test("-p", "openape-session", "--lib", "--", "--nocapture"),
            _cargo_test(
                "-p",
                "openape-assembly",
                "--",
                "--nocapture",
                "--skip",
                "device_lock_process_helper",
            ),
        ),
    ),
    Scenario(
        id="cli-daemon",
        requirement="M5-37 两端共跑 · CLI/daemon 集成",
        description="不依赖硬件通道的 CLI、daemon 与脚本宿主集成测试",
        required_on=("linux", "windows"),
        commands=(
            _cargo_test("-p", "openape-workbench", "--lib", "takeover::tests::faults"),
            _cargo_test("-p", "openape-history", "--lib"),
            _cargo_test("-p", "openape-proto", "-p", "openape-diag", "--lib"),
            # lifecycle 先构建同包 worker，供干净检出的 daemon 脚本集成测试启动。
            _cargo_test(
                "-p",
                "openape-script",
                "--lib",
                "--test",
                "lifecycle",
                "--test", "sandbox",
                "--test", "isolation",
                "--test", "host_state_guard",
                "--test", "cache_integrity",
                "--test", "host_accounting",
                "--test", "lua_bounds",
                "--test", "wire_bounds",
                "--test", "lua_diagnostics_contract",
                "--test", "worker_isolation_contract",
                "--",
                "--nocapture",
            ),
            _cargo_test(
                "-p",
                "openape-daemon",
                "--lib",
                "--test",
                "adapter",
                "--test",
                "config_tx",
                "--test",
                "script_intent",
                "--test",
                "recording",
                "--test", "runtime_e2e",
                "--test", "lease",
                "--test", "transaction",
                "--test", "mixed",
                "--test", "control",
                "--test", "demo",
                "--",
                "--nocapture",
            ),
            _cargo_test(
                "-p",
                "openape-cli",
                "--lib",
                "--test",
                "probe_source",
                "--test", "assisted",
                "--test", "assisted_schema",
                "--test", "assisted_raw_hex",
                "--test", "assisted_calibration",
                "--test", "mcp_resources_prompts",
                "--test", "structured_diagnostics",
                "-p", "openape-desktop-source", "--test", "desktop_session",
                "--test", "assisted_script",
                "--test", "assisted_queries",
                "--test", "assisted_lease",
                "--test", "assisted_formats",
                "--test", "assisted_config",
                "--test", "assisted_dual",
                "--test", "report",
                "--test", "p10_compatibility",
                "--test", "registered_actions",
                "--",
                "--nocapture",
            ),
            _cargo_test("-p", "openape-desktop-source", "--test", "dual_channel", "business_history::"),
        ),
    ),
    # daemon 的 vcan 集成测试会请求 ui/dist，干净检出时必须先完成生产构建。
    Scenario(
        id="frontend",
        requirement="M5-37 Linux 专属 · 前端检查",
        description="Web 前端生产构建",
        required_on=("linux",),
        commands=(_cmd("npm", "run", "build", cwd="ui"),),
        case_mode="check",
    ),
    Scenario(
        id="vcan",
        requirement="M5-37 Linux 专属 · vcan",
        description="vcan 上的 SocketCAN、模拟 ECU、daemon 与 CLI 链路",
        required_on=("linux",),
        commands=(
            _cargo_test(
                "-p",
                "openape-bus-socketcan",
                "--test",
                "vcan",
                "--",
                "--nocapture",
                "--skip",
                "fd",
            ),
            _cargo_test(
                "-p",
                "openape-sim-ecu",
                "--test",
                "vcan_daq",
                "--test",
                "vcan_quirk",
                "--test",
                "vcan_slave",
                "--",
                "--nocapture",
            ),
            _cargo_test(
                "-p",
                "openape-daemon",
                "--test",
                "service",
                "--test",
                "stream",
                "--test",
                "grpcweb_stream",
                "--",
                "--nocapture",
                "--skip",
                "headless_chrome_renders_the_curve",
            ),
            _cargo_test(
                "-p",
                "openape-cli",
                "--test",
                "e2e",
                "--test",
                "calibration_cli",
                "--test",
                "write_flow",
                "--test",
                "via_daemon",
                "--",
                "--nocapture",
            ),
        ),
    ),
    Scenario(
        id="can-fd",
        requirement="M5-37 Linux 专属 · CAN-FD",
        description="CAN-FD 帧长、经典帧兼容与 MTU 判定测试",
        required_on=("linux",),
        commands=(
            _cargo_test(
                "-p",
                "openape-bus-socketcan",
                "--test",
                "vcan",
                "--",
                "--nocapture",
                "fd",
            ),
        ),
    ),
    Scenario(
        id="socketcand",
        requirement="M5-37 Linux 专属 · socketcand",
        description="socketcand 经 vcan 的 CONNECT 与 DAQ 端到端测试",
        required_on=("linux",),
        commands=(
            _cargo_test(
                "-p",
                "openape-bus-socketcand",
                "--test",
                "vcan",
                "--",
                "--nocapture",
            ),
        ),
    ),
    Scenario(
        id="windows-adapters",
        requirement="M5-37 Windows 专属 · 适配层",
        description="Windows 总线适配层、启动分支与 Tauri 壳测试",
        required_on=("windows",),
        commands=(
            _cargo_test("-p", "openape-bus-zlg", "--", "--nocapture"),
            _cargo_test(
                "-p",
                "openape-daemon",
                "--lib",
                "boot",
                "--",
                "--nocapture",
            ),
            _cargo_test("-p", "openape-desktop-shell", "-p", "openape-desktop-source", "-p", "openape-workbench", "--", "--nocapture"),
            _cargo_test("-p", "openape-ui-tauri", "--", "--nocapture"),
        ),
    ),
)


def normalize_platform(value: str) -> str:
    raw = value.strip().lower()
    if raw in ("linux", "linux2") or raw.startswith("ubuntu"):
        return "linux"
    if raw in ("windows", "win32") or raw.startswith("windows-"):
        return "windows"
    raise ValueError(f"不支持的平台：{value}（可选：{', '.join(PLATFORMS)}）")


def current_platform() -> str:
    return normalize_platform(sys.platform)


def required_scenarios(platform: str) -> tuple[Scenario, ...]:
    normalized = normalize_platform(platform)
    return tuple(
        scenario
        for scenario in SCENARIOS
        if normalized in scenario.required_on
    )


def find_scenario(scenario_id: str) -> Scenario | None:
    return next((scenario for scenario in SCENARIOS if scenario.id == scenario_id), None)


def scenario_matrix(platform: str | None = None) -> dict[str, list[dict[str, object]]]:
    platforms = (normalize_platform(platform),) if platform else PLATFORMS
    matrix: dict[str, list[dict[str, object]]] = {}
    for name in platforms:
        matrix[name] = [
            {
                "id": scenario.id,
                "requirement": scenario.requirement,
                "description": scenario.description,
                "required": True,
                "case_mode": scenario.case_mode,
                "timeout_seconds": scenario.timeout_seconds,
                "commands": [
                    {"argv": list(command.argv), "cwd": command.cwd}
                    for command in scenario.commands
                ],
            }
            for scenario in required_scenarios(name)
        ]
    return matrix


def matrix_payload(platform: str | None = None) -> dict[str, object]:
    return {"schema_version": SCHEMA_VERSION, "platforms": scenario_matrix(platform)}


def _clean_text(text: str | bytes | None) -> str:
    if text is None:
        return ""
    if isinstance(text, bytes):
        text = text.decode("utf-8", "replace")
    return ANSI_ESCAPE.sub("", text)


def _dedupe(values: Iterable[str]) -> list[str]:
    seen: set[str] = set()
    result: list[str] = []
    for value in values:
        cleaned = value.strip()
        if cleaned and cleaned not in seen:
            seen.add(cleaned)
            result.append(cleaned)
    return result


def extract_skip_reasons(text: str) -> list[str]:
    clean = _clean_text(text)
    reasons: list[str] = []
    for match in CARGO_IGNORED.finditer(clean):
        reasons.append(match.group(1) or "测试框架标记为 ignored")
    for line in clean.splitlines():
        stripped = line.strip()
        match = re.match(r"^skipped\s+(['\"]).*?\1(?::\s*(.*))?$", stripped, re.IGNORECASE)
        if match:
            reasons.append(match.group(2) or "unittest 报告跳过")
            continue
        match = re.match(
            r"^(?:跳过|skip(?:ped)?)\s*[:：]\s*(.*)$",
            stripped,
            re.IGNORECASE,
        )
        if match:
            reasons.append(match.group(1) or "测试输出报告跳过")
    return _dedupe(reasons)


def parse_test_output(text: str) -> dict[str, object]:
    clean = _clean_text(text)
    skip_reasons = extract_skip_reasons(clean)
    cargo_results = list(CARGO_RESULT.finditer(clean))
    if cargo_results:
        passed = sum(int(match.group(1)) for match in cargo_results)
        failed = sum(int(match.group(2)) for match in cargo_results)
        skipped = sum(int(match.group(3)) for match in cargo_results)
        return {
            "parsed": True,
            "case_count": passed + failed + skipped,
            "counts": {"passed": passed, "failed": failed, "skipped": skipped},
            "skip_reasons": skip_reasons,
        }

    ran = UNITTEST_RAN.search(clean)
    result = UNITTEST_RESULT.search(clean)
    if ran and result:
        total = int(ran.group(1))
        details = result.group(2) or ""
        skipped = _int_option(details, "skipped")
        failed = _int_option(details, "failures") + _int_option(details, "errors")
        passed = max(total - failed - skipped, 0)
        if result.group(1) == "OK" and failed:
            failed = 0
        return {
            "parsed": True,
            "case_count": total,
            "counts": {"passed": passed, "failed": failed, "skipped": skipped},
            "skip_reasons": skip_reasons,
        }

    return {
        "parsed": False,
        "case_count": 0,
        "counts": {"passed": 0, "failed": 0, "skipped": 0},
        "skip_reasons": skip_reasons,
    }


def _int_option(details: str, name: str) -> int:
    match = re.search(rf"\b{re.escape(name)}=(\d+)", details)
    return int(match.group(1)) if match else 0


def _combined_output(stdout: str | bytes | None, stderr: str | bytes | None) -> str:
    parts = []
    for part in (stdout, stderr):
        cleaned = _clean_text(part).rstrip()
        if cleaned:
            parts.append(cleaned)
    return "\n".join(parts)


def _failure_log(command: Sequence[str], cwd: str, exit_code: int, output: str) -> str:
    header = f"$ {shlex.join(command)} [{cwd}] (exit {exit_code})"
    body = output.rstrip()
    return f"{header}\n{body}" if body else header


def run_scenario(
    scenario: Scenario,
    platform: str,
    commit: str,
    root: Path = ROOT,
) -> dict[str, object]:
    normalized_platform = normalize_platform(platform)
    if scenario.case_mode not in ("tests", "check"):
        raise ValueError(f"未知 case_mode：{scenario.case_mode}")
    if not commit.strip():
        raise ValueError("提交号不能为空")

    started = time.monotonic()
    counts = {"passed": 0, "failed": 0, "skipped": 0}
    skip_reasons: list[str] = []
    failure_logs: list[str] = []
    receipts = []
    first_failure_code = 0
    environment = {**os.environ, "CARGO_TERM_COLOR": "never"}

    for command in scenario.commands:
        argv = list(command.argv)
        cwd_path = root / command.cwd
        try:
            completed = subprocess.run(
                argv,
                cwd=cwd_path,
                env=environment,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=scenario.timeout_seconds,
            )
            output = _combined_output(completed.stdout, completed.stderr)
            exit_code = completed.returncode
            if scenario.id == "cli-daemon" and exit_code == 0:
                receipts.append(completed.stdout or "")
        except subprocess.TimeoutExpired as error:
            output = _combined_output(error.stdout, error.stderr)
            exit_code = 124
            message = f"命令超时（{scenario.timeout_seconds}s）"
            output = f"{output}\n{message}".strip()
        except OSError as error:
            output = f"{type(error).__name__}: {error}"
            exit_code = 127

        if scenario.case_mode == "check":
            parsed = {
                "case_count": 1,
                "counts": {
                    "passed": 1 if exit_code == 0 else 0,
                    "failed": 0 if exit_code == 0 else 1,
                    "skipped": 0,
                },
                "skip_reasons": extract_skip_reasons(output),
            }
        else:
            parsed = parse_test_output(output)

        command_counts = parsed["counts"]
        for key in counts:
            counts[key] += int(command_counts[key])
        skip_reasons.extend(parsed["skip_reasons"])

        if exit_code != 0 or int(command_counts["failed"]) > 0:
            if first_failure_code == 0:
                first_failure_code = exit_code or 1
            failure_logs.append(
                _failure_log(argv, command.cwd, exit_code, output)
            )

    if scenario.id == "cli-daemon":
        missing = p10_guard.missing_tests("\n".join(receipts))
        if missing:
            first_failure_code = first_failure_code or 1
            failure_logs.append("P10.19 缺少成功回执 " + ", ".join(missing))
    skip_reasons = _dedupe(skip_reasons)
    executed = counts["passed"] + counts["failed"]
    if counts["skipped"] > 0 and not skip_reasons:
        skip_reasons.append("测试框架报告了跳过用例")
    failure_log = "\n\n".join(failure_logs)

    if first_failure_code != 0 or counts["failed"] > 0 or failure_log:
        status = "failed"
    elif executed == 0:
        status = "skipped" if counts["skipped"] > 0 or skip_reasons else "zero_executed"
    elif counts["skipped"] > 0 or skip_reasons:
        status = "skipped"
    else:
        status = "passed"

    return {
        "schema_version": SCHEMA_VERSION,
        "kind": "regression-scenario",
        "scenario": scenario.id,
        "requirement": scenario.requirement,
        "commit": commit.strip(),
        "platform": normalized_platform,
        "machine": platform_lib.machine(),
        "required": normalized_platform in scenario.required_on,
        "status": status,
        "case_count": sum(counts.values()),
        "counts": counts,
        "exit_code": first_failure_code,
        "commands": [
            {"argv": list(command.argv), "cwd": command.cwd}
            for command in scenario.commands
        ],
        "duration_seconds": round(time.monotonic() - started, 3),
        "failure_log": failure_log,
        "skip_reason": "; ".join(skip_reasons) if skip_reasons else None,
    }


def git_commit(root: Path = ROOT) -> str:
    try:
        completed = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
    except OSError as error:
        raise RuntimeError(f"无法执行 git：{error}") from error
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout).strip()
        raise RuntimeError(f"无法读取当前提交号：{detail}")
    commit = completed.stdout.strip()
    if not commit:
        raise RuntimeError("git 返回了空提交号")
    return commit


def write_json(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    rendered = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    path.write_text(rendered, encoding="utf-8")


def _is_non_negative_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def validate_report(report: object) -> tuple[dict[str, object] | None, list[dict[str, str]]]:
    if not isinstance(report, dict):
        return None, [{"code": "invalid_report", "message": "报告顶层必须是 JSON 对象"}]

    issues: list[dict[str, str]] = []
    required_fields = (
        "scenario",
        "commit",
        "platform",
        "status",
        "case_count",
        "counts",
        "exit_code",
        "failure_log",
        "skip_reason",
    )
    missing = [field for field in required_fields if field not in report]
    if missing:
        issues.append(
            {
                "code": "invalid_report",
                "message": "报告缺少字段：" + ", ".join(missing),
            }
        )
        return None, issues

    schema_version = report.get("schema_version", SCHEMA_VERSION)
    if schema_version != SCHEMA_VERSION:
        issues.append(
            {
                "code": "invalid_report",
                "message": f"不支持的报告 schema_version：{schema_version}",
            }
        )

    scenario_id = report.get("scenario")
    scenario = find_scenario(scenario_id) if isinstance(scenario_id, str) else None
    if scenario is None:
        issues.append(
            {
                "code": "unknown_scenario",
                "message": f"报告包含未知场景：{scenario_id!r}",
            }
        )

    platform_value = report.get("platform")
    report_platform: str | None = None
    if isinstance(platform_value, str):
        try:
            report_platform = normalize_platform(platform_value)
        except ValueError as error:
            issues.append({"code": "invalid_platform", "message": str(error)})
    else:
        issues.append(
            {
                "code": "invalid_platform",
                "message": "报告 platform 必须是字符串",
            }
        )

    if scenario is not None and report_platform is not None:
        if report_platform not in scenario.required_on:
            issues.append(
                {
                    "code": "invalid_platform",
                    "message": (
                        f"场景 {scenario.id} 不适用于平台 {report_platform}"
                    ),
                }
            )

    commit = report.get("commit")
    if not isinstance(commit, str) or not commit.strip():
        issues.append({"code": "invalid_report", "message": "commit 必须是非空字符串"})

    status = report.get("status")
    if status not in STATUSES:
        issues.append(
            {
                "code": "invalid_report",
                "message": f"未知状态：{status!r}",
            }
        )

    case_count = report.get("case_count")
    if not _is_non_negative_int(case_count):
        issues.append({"code": "invalid_report", "message": "case_count 必须是非负整数"})

    raw_counts = report.get("counts")
    counts: dict[str, int] | None = None
    if not isinstance(raw_counts, dict):
        issues.append({"code": "invalid_report", "message": "counts 必须是对象"})
    else:
        if all(_is_non_negative_int(raw_counts.get(key)) for key in ("passed", "failed", "skipped")):
            counts = {key: int(raw_counts[key]) for key in ("passed", "failed", "skipped")}
        else:
            issues.append(
                {
                    "code": "invalid_report",
                    "message": "counts.passed/failed/skipped 必须是非负整数",
                }
            )

    exit_code = report.get("exit_code")
    if not isinstance(exit_code, int) or isinstance(exit_code, bool):
        issues.append({"code": "invalid_report", "message": "exit_code 必须是整数"})

    failure_log = report.get("failure_log")
    if failure_log is None:
        failure_log = ""
    elif not isinstance(failure_log, str):
        issues.append({"code": "invalid_report", "message": "failure_log 必须是字符串"})

    skip_reason = report.get("skip_reason")
    if skip_reason is not None and not isinstance(skip_reason, str):
        issues.append({"code": "invalid_report", "message": "skip_reason 必须是字符串或 null"})
    if isinstance(skip_reason, str) and not skip_reason.strip():
        skip_reason = None

    if (
        _is_non_negative_int(case_count)
        and counts is not None
        and case_count != sum(counts.values())
    ):
        issues.append(
            {
                "code": "invalid_report",
                "message": "case_count 与 counts 之和不一致",
            }
        )

    if issues:
        return None, issues

    assert scenario is not None
    assert report_platform is not None
    assert counts is not None
    return (
        {
            "schema_version": SCHEMA_VERSION,
            "kind": report.get("kind", "regression-scenario"),
            "scenario": scenario.id,
            "requirement": report.get("requirement", scenario.requirement),
            "commit": commit.strip(),
            "platform": report_platform,
            "machine": report.get("machine"),
            "required": report_platform in scenario.required_on,
            "status": status,
            "case_count": int(case_count),
            "counts": counts,
            "exit_code": int(exit_code),
            "failure_log": failure_log,
            "skip_reason": skip_reason,
        },
        [],
    )


def _failure(
    code: str,
    message: str,
    *,
    platform: str | None = None,
    scenario: str | None = None,
    failure_log: str = "",
    skip_reason: str | None = None,
) -> dict[str, object]:
    return {
        "code": code,
        "platform": platform,
        "scenario": scenario,
        "message": message,
        "failure_log": failure_log,
        "skip_reason": skip_reason,
    }


def _scenario_record(
    platform: str,
    scenario: Scenario,
    report: dict[str, object] | None,
) -> dict[str, object]:
    if report is None:
        return {
            "platform": platform,
            "scenario": scenario.id,
            "requirement": scenario.requirement,
            "required": True,
            "present": False,
            "status": "missing",
            "case_count": 0,
            "counts": {"passed": 0, "failed": 0, "skipped": 0},
            "failure_log": "",
            "skip_reason": None,
        }
    return {
        "platform": platform,
        "scenario": scenario.id,
        "requirement": report["requirement"],
        "required": True,
        "present": True,
        "status": report["status"],
        "case_count": report["case_count"],
        "counts": report["counts"],
        "failure_log": report["failure_log"],
        "skip_reason": report["skip_reason"],
    }


def _evaluate_report(report: dict[str, object], required: bool = True) -> list[dict[str, object]]:
    platform = str(report["platform"])
    scenario = str(report["scenario"])
    counts = report["counts"]
    assert isinstance(counts, dict)
    executed = int(counts["passed"]) + int(counts["failed"])
    failure_log = str(report["failure_log"])
    skip_reason = report["skip_reason"]
    status = str(report["status"])
    exit_code = int(report["exit_code"])

    if status == "failed" or exit_code != 0 or int(counts["failed"]) > 0 or failure_log.strip():
        return [
            _failure(
                "scenario_failed",
                "场景执行失败或报告含失败日志",
                platform=platform,
                scenario=scenario,
                failure_log=failure_log,
                skip_reason=skip_reason if isinstance(skip_reason, str) else None,
            )
        ]

    if required and (status == "skipped" or int(counts["skipped"]) > 0 or skip_reason):
        reason = skip_reason if isinstance(skip_reason, str) else "测试框架报告了跳过用例"
        return [
            _failure(
                "skipped",
                f"必跑场景被跳过：{reason}",
                platform=platform,
                scenario=scenario,
                skip_reason=reason,
            )
        ]

    if required and executed == 0:
        return [
            _failure(
                "zero_executed",
                "必跑场景执行了 0 个用例",
                platform=platform,
                scenario=scenario,
            )
        ]

    if not required:
        return []

    if status != "passed":
        return [
            _failure(
                "invalid_report",
                f"报告状态与统计不一致：{status}",
                platform=platform,
                scenario=scenario,
            )
        ]
    return []


def aggregate_reports(
    reports: Iterable[object],
    platforms: Sequence[str] | None = None,
    *,
    expected_commit: str | None = None,
    input_failures: Sequence[dict[str, object]] = (),
) -> tuple[dict[str, object], int]:
    failures = [dict(item) for item in input_failures]
    valid_by_key: dict[tuple[str, str], dict[str, object]] = {}

    for index, raw_report in enumerate(reports):
        report, issues = validate_report(raw_report)
        if report is None:
            for issue in issues:
                failures.append(
                    _failure(
                        issue["code"],
                        f"第 {index + 1} 份报告无效：{issue['message']}",
                    )
                )
            continue
        key = (str(report["platform"]), str(report["scenario"]))
        if key in valid_by_key:
            failures.append(
                _failure(
                    "duplicate_report",
                    "同一平台与场景出现多份报告",
                    platform=key[0],
                    scenario=key[1],
                )
            )
            continue
        valid_by_key[key] = report

    target_platforms: list[str] = []
    if platforms is not None and list(platforms):
        for value in platforms:
            try:
                normalized = normalize_platform(value)
            except ValueError as error:
                failures.append(_failure("invalid_platform", str(error)))
                continue
            if normalized not in target_platforms:
                target_platforms.append(normalized)
    else:
        for platform in PLATFORMS:
            if any(key[0] == platform for key in valid_by_key):
                target_platforms.append(platform)

    if not target_platforms and not valid_by_key:
        failures.append(_failure("no_reports", "没有可汇总的回归报告"))
    elif not target_platforms:
        failures.append(_failure("no_reports", "报告中的平台均不在回归矩阵内"))

    scoped_reports = {
        key: report
        for key, report in valid_by_key.items()
        if key[0] in target_platforms
    }
    commits = sorted({str(report["commit"]) for report in scoped_reports.values()})
    if len(commits) > 1:
        failures.append(
            _failure(
                "commit_mismatch",
                "报告来自不同提交：" + ", ".join(commits),
            )
        )
    if expected_commit:
        for platform, scenario_id in scoped_reports:
            report = scoped_reports[(platform, scenario_id)]
            if report["commit"] != expected_commit:
                failures.append(
                    _failure(
                        "commit_mismatch",
                        f"报告提交 {report['commit']} 与期望 {expected_commit} 不一致",
                        platform=platform,
                        scenario=scenario_id,
                    )
                )

    scenario_records: list[dict[str, object]] = []
    for platform in target_platforms:
        for scenario in required_scenarios(platform):
            key = (platform, scenario.id)
            report = scoped_reports.get(key)
            if report is None:
                scenario_records.append(_scenario_record(platform, scenario, None))
                failures.append(
                    _failure(
                        "missing_report",
                        f"缺少必跑场景报告：{platform}/{scenario.id}",
                        platform=platform,
                        scenario=scenario.id,
                    )
                )
                continue
            scenario_records.append(_scenario_record(platform, scenario, report))
            required = platform in scenario.required_on
            failures.extend(_evaluate_report(report, required=required))

    totals = {"passed": 0, "failed": 0, "skipped": 0}
    for record in scenario_records:
        counts = record["counts"]
        assert isinstance(counts, dict)
        for key in totals:
            totals[key] += int(counts[key])
    totals["executed"] = totals["passed"] + totals["failed"]
    case_count = sum(int(record["case_count"]) for record in scenario_records)

    summary_commit: str | None
    if len(commits) == 1:
        summary_commit = commits[0]
    else:
        summary_commit = None

    status = "passed" if not failures else "failed"
    summary = {
        "schema_version": SCHEMA_VERSION,
        "kind": "regression-summary",
        "status": status,
        "commit": summary_commit,
        "platform": target_platforms[0] if len(target_platforms) == 1 else None,
        "platforms": target_platforms,
        "case_count": case_count,
        "counts": totals,
        "scenarios": scenario_records,
        "failures": failures,
    }
    return summary, 0 if status == "passed" else 1


def load_reports(
    report_dirs: Sequence[Path],
    report_files: Sequence[Path],
) -> tuple[list[object], list[dict[str, object]]]:
    reports: list[object] = []
    failures: list[dict[str, object]] = []
    seen: set[Path] = set()

    def load_file(path: Path) -> None:
        resolved = path.resolve()
        if resolved in seen:
            return
        seen.add(resolved)
        if not path.is_file():
            failures.append(
                _failure("missing_report", f"报告文件缺失：{path}")
            )
            return
        try:
            reports.append(json.loads(path.read_text(encoding="utf-8")))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            failures.append(
                _failure("invalid_report", f"无法读取报告 {path}：{error}")
            )

    for directory in report_dirs:
        if not directory.exists():
            failures.append(
                _failure("missing_report", f"报告目录缺失：{directory}")
            )
            continue
        if not directory.is_dir():
            failures.append(
                _failure("invalid_report", f"报告路径不是目录：{directory}")
            )
            continue
        for path in sorted(directory.rglob("*.json")):
            if path.name.startswith("_"):
                continue
            load_file(path)

    for path in report_files:
        load_file(path)

    return reports, failures


def _run_summary(
    reports: Sequence[dict[str, object]],
    platform: str,
    commit: str,
) -> tuple[dict[str, object], int]:
    failures: list[dict[str, object]] = []
    records: list[dict[str, object]] = []
    for report in reports:
        scenario = find_scenario(str(report["scenario"]))
        assert scenario is not None
        records.append(_scenario_record(platform, scenario, report))
        failures.extend(_evaluate_report(report, required=True))

    totals = {"passed": 0, "failed": 0, "skipped": 0}
    for report in reports:
        counts = report["counts"]
        assert isinstance(counts, dict)
        for key in totals:
            totals[key] += int(counts[key])
    totals["executed"] = totals["passed"] + totals["failed"]
    summary = {
        "schema_version": SCHEMA_VERSION,
        "kind": "regression-run",
        "status": "passed" if not failures else "failed",
        "commit": commit,
        "platform": platform,
        "platforms": [platform],
        "case_count": sum(int(report["case_count"]) for report in reports),
        "counts": totals,
        "scenarios": records,
        "failures": failures,
    }
    return summary, 0 if not failures else 1


def _emit_json(payload: object, output: Path | None = None) -> None:
    rendered = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    if output is not None:
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(rendered, encoding="utf-8")
    sys.stdout.write(rendered)


def _command_list(args: argparse.Namespace) -> int:
    try:
        payload = matrix_payload(args.platform)
    except ValueError as error:
        print(f"错误：{error}", file=sys.stderr)
        return 2
    if args.json:
        _emit_json(payload)
        return 0
    platforms = payload["platforms"]
    assert isinstance(platforms, dict)
    for platform, scenarios in platforms.items():
        print(f"[{platform}] 必跑 {len(scenarios)} 项")
        for scenario in scenarios:
            print(f"- {scenario['id']}: {scenario['description']}")
    return 0


def _command_run(args: argparse.Namespace) -> int:
    try:
        platform = normalize_platform(args.platform or current_platform())
    except ValueError as error:
        print(f"错误：{error}", file=sys.stderr)
        return 2

    required = required_scenarios(platform)
    explicit_selection = bool(args.scenario)
    if explicit_selection:
        selected: list[Scenario] = []
        seen: set[str] = set()
        for scenario_id in args.scenario:
            if scenario_id in seen:
                continue
            seen.add(scenario_id)
            scenario = find_scenario(scenario_id)
            if scenario is None:
                print(f"错误：未知场景 {scenario_id}", file=sys.stderr)
                return 2
            if platform not in scenario.required_on:
                print(
                    f"错误：场景 {scenario_id} 不属于平台 {platform} 的必跑项",
                    file=sys.stderr,
                )
                return 2
            selected.append(scenario)
    else:
        selected = list(required)

    if not selected:
        print(f"错误：平台 {platform} 没有必跑场景", file=sys.stderr)
        return 2

    try:
        commit = git_commit(ROOT)
    except RuntimeError as error:
        print(f"错误：{error}", file=sys.stderr)
        return 2

    report_dir = args.report_dir or (DEFAULT_REPORT_ROOT / platform)
    reports: list[dict[str, object]] = []
    try:
        for scenario in selected:
            report = run_scenario(scenario, platform, commit)
            write_json(report_dir / f"{scenario.id}.json", report)
            reports.append(report)

        if explicit_selection:
            summary, exit_code = _run_summary(reports, platform, commit)
        else:
            summary, exit_code = aggregate_reports(
                reports,
                [platform],
                expected_commit=commit,
            )
            write_json(report_dir / SUMMARY_FILENAME, summary)
    except OSError as error:
        print(f"错误：写入报告失败：{error}", file=sys.stderr)
        return 2

    _emit_json(summary)
    return exit_code


def _command_aggregate(args: argparse.Namespace) -> int:
    platforms: list[str] = []
    for value in args.platform:
        try:
            normalized = normalize_platform(value)
        except ValueError as error:
            print(f"错误：{error}", file=sys.stderr)
            return 2
        if normalized not in platforms:
            platforms.append(normalized)

    report_dirs = list(args.report_dir or [])
    report_files = list(args.report or [])
    if not report_dirs and not report_files:
        if not platforms:
            try:
                platforms = [current_platform()]
            except ValueError as error:
                print(f"错误：{error}", file=sys.stderr)
                return 2
        report_dirs = [DEFAULT_REPORT_ROOT / platform for platform in platforms]

    loaded, load_failures = load_reports(report_dirs, report_files)
    summary, exit_code = aggregate_reports(
        loaded,
        platforms or None,
        expected_commit=args.expected_commit,
        input_failures=load_failures,
    )
    try:
        _emit_json(summary, args.output)
    except OSError as error:
        print(f"错误：写入汇总失败：{error}", file=sys.stderr)
        return 2
    return exit_code


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    list_parser = subparsers.add_parser("list", help="列出统一场景矩阵")
    list_parser.add_argument("--platform", help="只列指定平台的必跑项")
    list_parser.add_argument("--json", action="store_true", help="输出 JSON")
    list_parser.set_defaults(handler=_command_list)

    run_parser = subparsers.add_parser("run", help="执行本机必跑场景并生成报告")
    run_parser.add_argument("--platform", help="目标平台，默认当前平台")
    run_parser.add_argument(
        "--scenario",
        action="append",
        default=[],
        help="只执行指定场景，可重复；默认执行该平台全部必跑项",
    )
    run_parser.add_argument(
        "--report-dir",
        type=Path,
        help="报告目录，默认 tmp/regression/<platform>",
    )
    run_parser.set_defaults(handler=_command_run)

    aggregate_parser = subparsers.add_parser(
        "aggregate",
        help="汇总报告并核对平台必跑项",
    )
    aggregate_parser.add_argument(
        "--platform",
        action="append",
        default=[],
        help="要求核对的平台，可重复",
    )
    aggregate_parser.add_argument(
        "--report-dir",
        action="append",
        type=Path,
        default=[],
        help="递归扫描报告 JSON 的目录，可重复",
    )
    aggregate_parser.add_argument(
        "--report",
        action="append",
        type=Path,
        default=[],
        help="显式报告文件，可重复",
    )
    aggregate_parser.add_argument(
        "--output",
        type=Path,
        help="汇总报告输出路径",
    )
    aggregate_parser.add_argument(
        "--expected-commit",
        help="要求所有报告来自该提交",
    )
    aggregate_parser.set_defaults(handler=_command_aggregate)

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return int(args.handler(args))


if __name__ == "__main__":
    raise SystemExit(main())
