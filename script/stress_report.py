#!/usr/bin/env python3
"""P4 双平台四小时压测的独立验收报告，仅使用 Python 标准库。"""

from __future__ import annotations

import argparse
import csv
import hashlib
import io
import json
import math
import re
import sys
from pathlib import Path
from typing import Any, Sequence


SCHEMA_VERSION = 1
REPORT_KIND = "openape-stress-acceptance"
EXPECTED_SECONDS = 14400
SEGMENT_SECONDS = 60
FULL_SEGMENTS = 240
EXPECTED_SEGMENTS = 241
EXPECTED_BURSTS = 240
AUDIT_PER_BURST = 28
EXPECTED_AUDIT = EXPECTED_BURSTS * AUDIT_PER_BURST
EXPECTED_RECOVERIES = EXPECTED_BURSTS
TRANSPORT = "XCP UDP headered, one datagram per tick"
CAN_SOURCE = "in-memory DBC"
RESOURCE_HEADER = ["elapsed_ms", "cpu_ms", "rss_bytes"]
WORKFLOWS = {
    "linux": ("Linux 压力测试", ".github/workflows/stress-linux.yml"),
    "windows": ("Windows 压力测试", ".github/workflows/stress-windows.yml"),
}
MANIFEST_FIELDS = frozenset({
    "sha", "platform", "seconds", "binary_sha256",
    "daq", "can", "transport", "can_source",
})
SEGMENT_FIELDS = frozenset({
    "rows", "elapsed_us", "window_rows", "p99_us_upper_bound",
    "max_us", "peak_sampled_backlog", "lost",
})
SUMMARY_FIELDS = frozenset({
    "verified", "rows", "bursts", "recoveries", "audit", "mf4_segments",
})
RUN_METADATA_FIELDS = frozenset({
    "id", "status", "conclusion", "event", "head_sha", "path",
})

SHA40 = re.compile(r"^[0-9a-f]{40}$")
SHA64 = re.compile(r"^[0-9a-f]{64}$")
RUN_ID = re.compile(r"^[1-9][0-9]{0,31}$")
UINT = re.compile(r"^[0-9]+$")

# 独立验收口径：现实 100 Hz、余量 130 Hz、突发头 10 秒 200 Hz 且其余
# 50 秒 100 Hz、恢复 100 Hz。这里不调用生产调度实现。
PHASES = (
    ("base", 0, 120, 100.0, 6000),
    ("margin", 120, 210, 130.0, 7800),
    ("burst", 210, 230, 7000.0 / 60.0, 7000),
    ("recovery", 230, 240, 100.0, 6000),
)
EXPECTED_STEADY_ROWS = sum((end - start) * rows for _, start, end, _, rows in PHASES)
EXPECTED_TOTAL_ROWS = EXPECTED_STEADY_ROWS + 1

ROW_TOLERANCE_RATIO = 0.005
ROW_TOLERANCE_FLOOR = 3
TOTAL_ROW_TOLERANCE_RATIO = 0.001
FREQUENCY_TOLERANCE_RATIO = 0.005
FREQUENCY_TOLERANCE_FLOOR_HZ = 0.25
BOUNDARY_TOLERANCE_US = 250_000
TERMINAL_OVERRUN_US = 5_000_000

MIN_RESOURCE_SAMPLES = 1400
MIN_RESOURCE_SPAN_MS = 14_000_000
MIN_RESOURCE_INTERVAL_MS = 8_000

# 只用于产生非权威提示；这些参考值不参与验收，也不是产品指标。
OBSERVATION_REFERENCES = {
    "cpu_percent_low": 1.0,
    "cpu_percent_high": 800.0,
    "rss_bytes_low": 1_048_576,
    "rss_bytes_high": 512 * 1024 * 1024,
    "rss_growth_bytes": 128 * 1024 * 1024,
    "p99_us": 250_000,
    "max_us": 5_000_000,
    "backlog": 600,
}
METRIC_POLICY_MESSAGE = (
    "CPU 比例、绝对 RSS/RSS 增长、P99、最大延迟与采样积压未获 P4 既定基线授权；"
    "仅展示原值和提示，不是产品指标，也不参与通过判定。"
)


def _failure(code: str, message: str, **context: object) -> dict[str, object]:
    return {"code": code, "message": message, **context}


def _expect(
    failures: list[dict[str, object]],
    condition: bool,
    code: str,
    message: str,
    **context: object,
) -> bool:
    if not condition:
        failures.append(_failure(code, message, **context))
    return condition


def _reject_constant(value: str) -> None:
    raise ValueError(f"不允许非有限 JSON 数值：{value}")


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"JSON 对象存在重复字段：{key}")
        result[key] = value
    return result


def _strict_json(text: str) -> Any:
    return json.loads(text, object_pairs_hook=_unique_object, parse_constant=_reject_constant)


def _read_file(
    path: Path,
    failures: list[dict[str, object]],
    code: str,
    label: str,
) -> tuple[bytes | None, dict[str, object] | None]:
    if not path.is_file() or path.is_symlink():
        failures.append(_failure(code, f"{label} 不存在或不是普通文件", path=str(path)))
        return None, None
    try:
        data = path.read_bytes()
    except OSError as error:
        failures.append(_failure(code, f"无法读取 {label}：{error}", path=str(path)))
        return None, None
    return data, {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}


def _phase(index: int) -> tuple[str, float, int] | None:
    return next(
        ((name, hz, rows) for name, start, end, hz, rows in PHASES if start <= index < end),
        None,
    )


def _row_bounds(expected: int) -> tuple[int, int]:
    tolerance = max(ROW_TOLERANCE_FLOOR, math.ceil(expected * ROW_TOLERANCE_RATIO))
    return expected - tolerance, expected + tolerance


def _frequency_tolerance(expected: float) -> float:
    return max(FREQUENCY_TOLERANCE_FLOOR_HZ, expected * FREQUENCY_TOLERANCE_RATIO)


def _check_keys(
    failures: list[dict[str, object]],
    value: dict[str, Any],
    required: frozenset[str],
    prefix: str,
    *,
    exact: bool,
) -> None:
    missing = sorted(required - set(value))
    _expect(failures, not missing, f"{prefix}_missing_fields", "缺少必需字段", fields=missing)
    if exact:
        extra = sorted(set(value) - required)
        _expect(failures, not extra, f"{prefix}_unexpected_fields", "含未知字段", fields=extra)


def validate_manifest(
    manifest: object,
    platform: str,
    expected_sha: str,
) -> list[dict[str, object]]:
    failures: list[dict[str, object]] = []
    if not isinstance(manifest, dict):
        return [_failure("manifest_not_object", "manifest.json 顶层必须是对象")]
    _check_keys(failures, manifest, MANIFEST_FIELDS, "manifest", exact=True)
    sha = manifest.get("sha")
    binary = manifest.get("binary_sha256")
    checks = (
        (isinstance(sha, str) and SHA40.fullmatch(sha) is not None, "manifest_sha_invalid",
         "manifest sha 必须是 40 位小写十六进制"),
        (sha == expected_sha, "manifest_sha_mismatch",
         f"manifest sha {sha!r} 与期望 {expected_sha!r} 不一致"),
        (manifest.get("platform") == platform, "manifest_platform_mismatch",
         f"manifest platform 应为 {platform!r}"),
        (type(manifest.get("seconds")) is int and manifest.get("seconds") == EXPECTED_SECONDS,
         "manifest_duration", f"manifest seconds 必须为 {EXPECTED_SECONDS}"),
        (isinstance(binary, str) and SHA64.fullmatch(binary) is not None,
         "manifest_binary_sha_invalid", "manifest binary_sha256 必须是 64 位小写十六进制"),
        (type(manifest.get("daq")) is int and manifest.get("daq") == 600,
         "manifest_daq", "manifest daq 必须为 600"),
        (type(manifest.get("can")) is int and manifest.get("can") == 100,
         "manifest_can", "manifest can 必须为 100"),
        (manifest.get("transport") == TRANSPORT, "manifest_transport",
         f"manifest transport 必须为 {TRANSPORT!r}"),
        (manifest.get("can_source") == CAN_SOURCE, "manifest_can_source",
         f"manifest can_source 必须为 {CAN_SOURCE!r}"),
    )
    for condition, code, message in checks:
        _expect(failures, condition, code, message)
    return failures


def validate_run_metadata(
    metadata: object,
    platform: str,
    run_id: str,
    expected_sha: str,
) -> list[dict[str, object]]:
    failures: list[dict[str, object]] = []
    if not isinstance(metadata, dict):
        return [_failure("run_metadata_not_object", "GitHub run 元数据顶层必须是对象")]
    _check_keys(failures, metadata, RUN_METADATA_FIELDS, "run_metadata", exact=False)
    expected_id = (
        int(run_id)
        if isinstance(run_id, str) and RUN_ID.fullmatch(run_id)
        else None
    )
    metadata_id = metadata.get("id")
    workflow_name, workflow_path = WORKFLOWS[platform]
    checks = (
        (type(metadata_id) is int, "run_metadata_id_type", "run 元数据 id 必须是整数"),
        (expected_id is not None and type(metadata_id) is int and metadata_id == expected_id,
         "run_metadata_id_mismatch", f"run 元数据 id 必须等于输入运行 ID {run_id!r}"),
        (metadata.get("status") == "completed", "run_metadata_status",
         f"run 元数据 status 必须为 'completed'，实际 {metadata.get('status')!r}"),
        (metadata.get("conclusion") == "success", "run_metadata_conclusion",
         f"run 元数据 conclusion 必须为 'success'，实际 {metadata.get('conclusion')!r}"),
        (metadata.get("event") == "workflow_dispatch", "run_metadata_event",
         f"run 元数据 event 必须为 'workflow_dispatch'，实际 {metadata.get('event')!r}"),
        (metadata.get("head_sha") == expected_sha, "run_metadata_head_sha",
         f"run 元数据 head_sha 必须等于期望提交 {expected_sha!r}"),
        (metadata.get("name", workflow_name) == workflow_name, "run_metadata_workflow_name",
         f"{platform} run 元数据 name 必须为 {workflow_name!r}"),
        (metadata.get("path") == workflow_path, "run_metadata_workflow_path",
         f"{platform} run 元数据 path 必须为 {workflow_path!r}"),
    )
    for condition, code, message in checks:
        _expect(failures, condition, code, message)
    return failures


def _parse_samples(
    text: str,
    failures: list[dict[str, object]],
) -> tuple[list[tuple[int, dict[str, Any]]], list[tuple[int, dict[str, Any]]], int]:
    segments: list[tuple[int, dict[str, Any]]] = []
    summaries: list[tuple[int, dict[str, Any]]] = []
    lines = text.splitlines()
    for line_number, line in enumerate(lines, 1):
        if not line.strip():
            failures.append(_failure("samples_blank_line", "samples.jsonl 不允许空行", line=line_number))
            continue
        try:
            row = _strict_json(line)
        except (json.JSONDecodeError, ValueError) as error:
            failures.append(
                _failure("samples_invalid_json", f"samples.jsonl 第 {line_number} 行无法解析：{error}",
                         line=line_number)
            )
            continue
        if not isinstance(row, dict):
            failures.append(
                _failure("samples_row_not_object", "samples.jsonl 每行必须是 JSON 对象", line=line_number)
            )
            continue
        keys = set(row)
        if keys == SEGMENT_FIELDS:
            segments.append((line_number, row))
        elif keys == SUMMARY_FIELDS:
            summaries.append((line_number, row))
        else:
            failures.append(
                _failure(
                    "samples_schema",
                    "samples.jsonl 行字段不符合分段记录或最终汇总",
                    line=line_number,
                    missing_segment=sorted(SEGMENT_FIELDS - keys),
                    missing_summary=sorted(SUMMARY_FIELDS - keys),
                    unexpected=sorted(keys - (SEGMENT_FIELDS | SUMMARY_FIELDS)),
                )
            )
    return segments, summaries, len(lines)


def analyze_samples(
    text: str,
    failures: list[dict[str, object]],
) -> tuple[dict[str, object], list[dict[str, object]]]:
    segments, summaries, last_line = _parse_samples(text, failures)
    conclusions: list[dict[str, object]] = []

    _expect(failures, len(segments) == EXPECTED_SEGMENTS, "segment_count",
            f"必须包含 {EXPECTED_SEGMENTS} 个分段记录（240 个完整分钟加终态行），"
            f"实际 {len(segments)}", actual=len(segments))
    _expect(failures, len(summaries) == 1, "summary_count",
            f"必须恰有 1 条最终 verified 汇总，实际 {len(summaries)}", actual=len(summaries))
    if len(summaries) == 1:
        _expect(failures, summaries[0][0] == last_line, "summary_not_last",
                "最终 verified 汇总必须是 samples.jsonl 最后一行", line=summaries[0][0])
    elif not summaries:
        failures.append(_failure("summary_missing", "samples.jsonl 缺少最终 verified 汇总"))

    previous_rows = 0
    previous_elapsed = 0
    window_rows: list[int] = []
    lost_values: list[int] = []
    p99_values: list[int] = []
    max_values: list[int] = []
    backlog_values: list[int] = []
    last_rows: int | None = None

    for index, (line_number, row) in enumerate(segments):
        before = len(failures)

        def check(condition: bool, code: str, message: str) -> None:
            _expect(failures, condition, code, message, line=line_number, segment=index)

        if not all(type(row.get(field)) is int for field in SEGMENT_FIELDS):
            check(False, "segment_field_type", "分段所有指标必须是整数")
            conclusions.append({"index": index, "line": line_number, "passed": False, "raw": row})
            continue

        rows, elapsed_us = row["rows"], row["elapsed_us"]
        window, p99_us, max_us = row["window_rows"], row["p99_us_upper_bound"], row["max_us"]
        backlog, lost = row["peak_sampled_backlog"], row["lost"]
        check(rows >= 0, "segment_rows_negative", "rows 不得为负")
        check(window > 0, "segment_window_rows", "window_rows 必须大于 0")
        check(elapsed_us > 0, "segment_elapsed", "elapsed_us 必须大于 0")
        check(p99_us >= 0 and max_us >= 0, "segment_latency_negative", "延迟指标不得为负")
        # Report::flush 输出 100 µs 直方图桶上界，饱和桶改报实测最大值。
        ceiling = ((max_us + 99) // 100) * 100 if max_us <= 999_900 else max_us
        check(p99_us == ceiling if window == 1 else p99_us <= ceiling and (p99_us <= max_us or p99_us == ceiling),
              "p99_above_max", f"p99 桶上界 {p99_us} 与 max_us {max_us} 不一致")
        check(backlog >= 0, "segment_backlog_negative", "采样积压不得为负")
        check(lost == 0, "lost", f"分段 lost 必须为 0，实际 {lost}")
        expected_cumulative = previous_rows + window
        check(rows == expected_cumulative, "segment_cumulative_rows",
              f"累计 rows 应为 {expected_cumulative}，实际 {rows}")
        previous_rows = rows
        last_rows = rows
        window_rows.append(window)
        lost_values.append(lost)
        p99_values.append(p99_us)
        max_values.append(max_us)
        backlog_values.append(backlog)

        phase_name: str | None = "terminal" if index >= FULL_SEGMENTS else None
        expected_hz: float | None = None
        expected_rows: int | None = None
        duration_us: int | None = None
        observed_hz: float | None = None

        if index < FULL_SEGMENTS:
            phase = _phase(index)
            assert phase is not None
            phase_name, expected_hz, expected_rows = phase
            low, high = _row_bounds(expected_rows)
            check(low <= window <= high, "segment_frequency_rows",
                  f"{phase_name} 段期望约 {expected_rows} 行（容差 {low}..{high}），实际 {window}")
            expected_boundary = (index + 1) * SEGMENT_SECONDS * 1_000_000
            check(abs(elapsed_us - expected_boundary) <= BOUNDARY_TOLERANCE_US,
                  "segment_elapsed_boundary",
                  f"分段边界应接近 {expected_boundary} us，实际 {elapsed_us} us")
            duration_us = elapsed_us - previous_elapsed
            check(duration_us > 0 and abs(duration_us - SEGMENT_SECONDS * 1_000_000) <= BOUNDARY_TOLERANCE_US,
                  "segment_duration",
                  f"分段时长应接近 {SEGMENT_SECONDS * 1_000_000} us，实际 {duration_us} us")
            if duration_us > 0:
                observed_hz = window * 1_000_000.0 / duration_us
                tolerance = _frequency_tolerance(expected_hz)
                check(abs(observed_hz - expected_hz) <= tolerance, "segment_frequency",
                      f"分段频率应为 {expected_hz:.3f} Hz（容差 ±{tolerance:.3f}），实际 {observed_hz:.3f} Hz")
        elif index == FULL_SEGMENTS:
            check(window == 1, "terminal_rows",
                  f"终态边界段只能包含触发结束的最后 1 行，实际 {window}")
            check(elapsed_us >= EXPECTED_SECONDS * 1_000_000, "terminal_short",
                  f"终态时间 {elapsed_us} us 短于 {EXPECTED_SECONDS} 秒")
            check(elapsed_us <= EXPECTED_SECONDS * 1_000_000 + TERMINAL_OVERRUN_US,
                  "terminal_overrun", f"终态时间 {elapsed_us} us 超出结束边界容差")
            check(elapsed_us == previous_elapsed, "terminal_elapsed",
                  f"终态行必须与前一分段边界同一时刻，实际 {elapsed_us} / {previous_elapsed}")
        else:
            check(False, "unexpected_segment", f"出现第 {index} 个分段，超过 4 小时结构")

        previous_elapsed = elapsed_us
        conclusions.append({
            "index": index, "line": line_number, "phase": phase_name,
            "window_rows": window, "cumulative_rows": rows, "elapsed_us": elapsed_us,
            "duration_us": duration_us, "expected_rows": expected_rows,
            "expected_hz": expected_hz,
            "observed_hz": round(observed_hz, 6) if observed_hz is not None else None,
            "p99_us_upper_bound": p99_us, "max_us": max_us,
            "peak_sampled_backlog": backlog, "lost": lost,
            "passed": len(failures) == before,
        })

    summary: dict[str, Any] | None = None
    if len(summaries) == 1:
        summary_line, summary = summaries[0]
        _expect(failures, summary.get("verified") is True, "summary_verified",
                "最终汇总 verified 必须为布尔 true", line=summary_line)
        for field in ("rows", "bursts", "recoveries", "audit", "mf4_segments"):
            _expect(failures, type(summary.get(field)) is int, "summary_field_type",
                    f"最终汇总 {field} 必须是整数", field=field, line=summary_line)
        summary_rows = summary.get("rows")
        if type(summary_rows) is int:
            _expect(failures, last_rows is None or summary_rows == last_rows,
                    "summary_rows_cumulative", f"汇总 rows {summary_rows} 与最后分段累计 {last_rows} 不符",
                    line=summary_line)
            _expect(failures, not window_rows or summary_rows == sum(window_rows),
                    "summary_rows_sum", f"汇总 rows 与分段行数之和 {sum(window_rows)} 不符",
                    line=summary_line)
            tolerance = max(ROW_TOLERANCE_FLOOR,
                            math.ceil(EXPECTED_TOTAL_ROWS * TOTAL_ROW_TOLERANCE_RATIO))
            _expect(failures, abs(summary_rows - EXPECTED_TOTAL_ROWS) <= tolerance,
                    "summary_rows_expected",
                    f"总行数应接近独立期望 {EXPECTED_TOTAL_ROWS}（容差 ±{tolerance}），"
                    f"实际 {summary_rows}", line=summary_line)

        bursts, recoveries = summary.get("bursts"), summary.get("recoveries")
        audit, mf4_segments = summary.get("audit"), summary.get("mf4_segments")
        _expect(failures, type(bursts) is int and bursts == EXPECTED_BURSTS, "summary_bursts",
                f"完成 4 小时应有 {EXPECTED_BURSTS} 轮突发，实际 {bursts!r}", line=summary_line)
        _expect(failures, type(recoveries) is int and recoveries == EXPECTED_RECOVERIES,
                "summary_recoveries",
                f"每轮突发应有 1 次恢复，共 {EXPECTED_RECOVERIES}，实际 {recoveries!r}",
                line=summary_line)
        if type(audit) is int and type(bursts) is int:
            _expect(failures, audit == bursts * AUDIT_PER_BURST, "summary_audit_relation",
                    f"审计数应等于突发数 × {AUDIT_PER_BURST}，期望 {bursts * AUDIT_PER_BURST}，"
                    f"实际 {audit}", line=summary_line)
        _expect(failures, type(audit) is int and audit == EXPECTED_AUDIT, "summary_audit",
                f"审计数应为 {EXPECTED_AUDIT}，实际 {audit!r}", line=summary_line)
        _expect(failures, type(mf4_segments) is int and mf4_segments == len(segments),
                "summary_mf4_segments",
                f"MF4 段数 {mf4_segments!r} 应等于分段记录数 {len(segments)}", line=summary_line)
        _expect(failures, type(mf4_segments) is int and mf4_segments == EXPECTED_SEGMENTS,
                "summary_mf4_segments_expected",
                f"MF4 段数应为 {EXPECTED_SEGMENTS}，实际 {mf4_segments!r}", line=summary_line)

    return ({
        "segment_count": len(segments),
        "expected_segment_count": EXPECTED_SEGMENTS,
        "segment_rows": sum(window_rows) if window_rows else None,
        "expected_total_rows": EXPECTED_TOTAL_ROWS,
        "summary": summary,
        "max_p99_us_upper_bound": max(p99_values) if p99_values else None,
        "max_latency_us": max(max_values) if max_values else None,
        "max_peak_sampled_backlog": max(backlog_values) if backlog_values else None,
        "lost_total": sum(lost_values) if lost_values else None,
    }, conclusions)


def _parse_resources(
    text: str,
    failures: list[dict[str, object]],
) -> list[tuple[int, int, int]] | None:
    try:
        rows = list(csv.reader(io.StringIO(text)))
    except csv.Error as error:
        failures.append(_failure("resources_invalid_csv", f"resources.csv 无法解析：{error}"))
        return None
    if not rows:
        failures.append(_failure("resources_empty", "resources.csv 为空"))
        return None
    if rows[0] != RESOURCE_HEADER:
        failures.append(_failure("resources_header",
                                 f"resources.csv 表头必须为 {','.join(RESOURCE_HEADER)}，实际 {rows[0]!r}"))
        return None
    parsed: list[tuple[int, int, int]] = []
    for line_number, row in enumerate(rows[1:], 2):
        if len(row) != 3 or any(UINT.fullmatch(value) is None for value in row):
            failures.append(_failure("resources_row",
                                     "resources.csv 每行必须恰有 3 个非负十进制整数", line=line_number))
            continue
        parsed.append((int(row[0]), int(row[1]), int(row[2])))
    return parsed


def analyze_resources(
    rows: Sequence[tuple[int, int, int]] | None,
    failures: list[dict[str, object]],
) -> dict[str, object]:
    if rows is None:
        return {}
    _expect(failures, len(rows) >= MIN_RESOURCE_SAMPLES, "resource_sample_count",
            f"资源采样至少 {MIN_RESOURCE_SAMPLES} 条，实际 {len(rows)}", actual=len(rows))
    if not rows:
        failures.append(_failure("resource_samples_empty", "resources.csv 没有数据行"))
        return {}

    first_elapsed, first_cpu, first_rss = rows[0]
    _expect(failures, first_elapsed >= MIN_RESOURCE_INTERVAL_MS, "resource_first_elapsed",
            f"首次资源采样应不早于 10 秒边界（容差到 {MIN_RESOURCE_INTERVAL_MS} ms），"
            f"实际 {first_elapsed} ms")
    previous_elapsed = 0
    previous_cpu = 0
    intervals: list[int] = []
    interval_cpu_percent: list[float] = []
    rss_values: list[int] = []
    for index, (elapsed_ms, cpu_ms, rss_bytes) in enumerate(rows):
        line_number = index + 2
        _expect(failures, elapsed_ms > previous_elapsed, "resource_elapsed_order",
                f"elapsed_ms 必须严格递增：{previous_elapsed} -> {elapsed_ms}", line=line_number)
        delta_elapsed = elapsed_ms - previous_elapsed
        if index > 0:
            intervals.append(delta_elapsed)
            _expect(failures, delta_elapsed >= MIN_RESOURCE_INTERVAL_MS, "resource_cadence",
                    f"10 秒采样间隔不得短于容差边界 {MIN_RESOURCE_INTERVAL_MS} ms，"
                    f"实际 {delta_elapsed} ms", line=line_number)
        _expect(failures, cpu_ms >= previous_cpu, "resource_cpu_order",
                f"cpu_ms 是累计进程时间，不得下降：{previous_cpu} -> {cpu_ms}", line=line_number)
        if delta_elapsed > 0:
            interval_cpu_percent.append((cpu_ms - previous_cpu) * 100.0 / delta_elapsed)
        _expect(failures, rss_bytes > 0, "resource_rss_nonpositive",
                f"存活进程 RSS 必须大于 0，实际 {rss_bytes}", line=line_number)
        rss_values.append(rss_bytes)
        previous_elapsed, previous_cpu = elapsed_ms, cpu_ms

    last_elapsed, last_cpu, last_rss = rows[-1]
    _expect(failures, last_elapsed >= MIN_RESOURCE_SPAN_MS, "resource_span",
            f"资源采样仅覆盖到 {last_elapsed} ms，短于 {MIN_RESOURCE_SPAN_MS} ms")
    rss_peak = max(rss_values)
    return {
        "sample_count": len(rows),
        "first_elapsed_ms": first_elapsed,
        "last_elapsed_ms": last_elapsed,
        "min_interval_ms": min(intervals) if intervals else None,
        "max_interval_ms": max(intervals) if intervals else None,
        "cpu_cumulative_ms": last_cpu,
        "cpu_average_percent": round(last_cpu * 100.0 / last_elapsed if last_elapsed > 0 else 0.0, 6),
        "cpu_peak_interval_percent": (
            round(max(interval_cpu_percent), 6) if interval_cpu_percent else None
        ),
        "rss_first_bytes": first_rss,
        "rss_peak_bytes": rss_peak,
        "rss_final_bytes": last_rss,
        "rss_growth_bytes": max(0, rss_peak - first_rss),
    }


def _advisories(
    sample_metrics: dict[str, object],
    resource_metrics: dict[str, object],
) -> list[dict[str, object]]:
    raw = {
        "cpu_average_percent": resource_metrics.get("cpu_average_percent"),
        "cpu_peak_interval_percent": resource_metrics.get("cpu_peak_interval_percent"),
        "rss_first_bytes": resource_metrics.get("rss_first_bytes"),
        "rss_peak_bytes": resource_metrics.get("rss_peak_bytes"),
        "rss_growth_bytes": resource_metrics.get("rss_growth_bytes"),
        "max_p99_us_upper_bound": sample_metrics.get("max_p99_us_upper_bound"),
        "max_latency_us": sample_metrics.get("max_latency_us"),
        "max_peak_sampled_backlog": sample_metrics.get("max_peak_sampled_backlog"),
    }
    advisories: list[dict[str, object]] = [{
        "code": "performance_not_product_metric",
        "product_metric": False,
        "authoritative": False,
        "message": METRIC_POLICY_MESSAGE,
        "raw": raw,
    }]
    observations = (
        ("cpu_low_observation", "cpu_average_percent", raw["cpu_average_percent"],
         OBSERVATION_REFERENCES["cpu_percent_low"], True, "全过程平均 CPU 比例"),
        ("cpu_high_observation", "cpu_average_percent", raw["cpu_average_percent"],
         OBSERVATION_REFERENCES["cpu_percent_high"], False, "全过程平均 CPU 比例"),
        ("cpu_peak_observation", "cpu_peak_interval_percent", raw["cpu_peak_interval_percent"],
         OBSERVATION_REFERENCES["cpu_percent_high"], False, "单采样间隔 CPU 比例"),
        ("rss_first_observation_low", "rss_first_bytes", raw["rss_first_bytes"],
         OBSERVATION_REFERENCES["rss_bytes_low"], True, "首次 RSS"),
        ("rss_peak_observation_high", "rss_peak_bytes", raw["rss_peak_bytes"],
         OBSERVATION_REFERENCES["rss_bytes_high"], False, "RSS 峰值"),
        ("rss_growth_observation", "rss_growth_bytes", raw["rss_growth_bytes"],
         OBSERVATION_REFERENCES["rss_growth_bytes"], False, "RSS 增长"),
        ("p99_observation", "max_p99_us_upper_bound", raw["max_p99_us_upper_bound"],
         OBSERVATION_REFERENCES["p99_us"], False, "分段最大 P99 上界"),
        ("max_latency_observation", "max_latency_us", raw["max_latency_us"],
         OBSERVATION_REFERENCES["max_us"], False, "分段最大延迟"),
        ("backlog_observation", "max_peak_sampled_backlog", raw["max_peak_sampled_backlog"],
         OBSERVATION_REFERENCES["backlog"], False, "采样峰值积压"),
    )
    for code, metric, value, reference, below, label in observations:
        if type(value) not in (int, float):
            continue
        if (below and value >= reference) or (not below and value <= reference):
            continue
        advisories.append({
            "code": code,
            "product_metric": False,
            "authoritative": False,
            "metric": metric,
            "value": value,
            "review_reference": reference,
            "message": (
                f"{label} 原值 {value!r} 超出脚本提醒参考 {reference!r}；"
                "该参考未获 P4 既定基线授权，不是产品指标，仅提示且不影响验收。"
            ),
        })
    return advisories


def inspect_platform(
    platform: str,
    artifact_dir: Path,
    run_id: str,
    metadata_path: Path,
    expected_sha: str,
) -> dict[str, object]:
    failures: list[dict[str, object]] = []
    artifacts: dict[str, object] = {}
    metadata_document: object = None
    metadata_artifact: dict[str, object] | None = None
    manifest: object = None
    sample_metrics: dict[str, object] = {}
    conclusions: list[dict[str, object]] = []
    resource_metrics: dict[str, object] = {}

    if not artifact_dir.is_dir():
        failures.append(_failure("artifact_directory", f"{platform} 产物目录不存在：{artifact_dir}"))
    else:
        for name in ("manifest.json", "samples.jsonl", "resources.csv"):
            data, identity = _read_file(artifact_dir / name, failures, "artifact_file",
                                        f"{platform}/{name}")
            if data is None or identity is None:
                continue
            artifacts[name] = identity
            try:
                text = data.decode("utf-8")
            except UnicodeError as error:
                failures.append(_failure("artifact_encoding",
                                         f"{platform}/{name} 不是有效 UTF-8：{error}", file=name))
                continue
            if name == "manifest.json":
                try:
                    manifest = _strict_json(text)
                except (json.JSONDecodeError, ValueError) as error:
                    failures.append(_failure("manifest_invalid_json",
                                             f"{platform}/manifest.json 无法解析：{error}"))
                else:
                    failures.extend(validate_manifest(manifest, platform, expected_sha))
            elif name == "samples.jsonl":
                sample_metrics, conclusions = analyze_samples(text, failures)
            else:
                resource_metrics = analyze_resources(_parse_resources(text, failures), failures)

    metadata_bytes, metadata_artifact = _read_file(
        metadata_path, failures, "run_metadata_file", f"{platform} GitHub run 元数据"
    )
    if metadata_bytes is not None:
        try:
            metadata_document = _strict_json(metadata_bytes.decode("utf-8"))
        except (UnicodeError, json.JSONDecodeError, ValueError) as error:
            failures.append(_failure("run_metadata_invalid_json",
                                     f"{platform} GitHub run 元数据无法解析：{error}"))
        else:
            failures.extend(validate_run_metadata(metadata_document, platform, run_id, expected_sha))

    passed = not failures
    return {
        "platform": platform,
        "artifact_directory": str(artifact_dir),
        "status": "passed" if passed else "failed",
        "passed": passed,
        "run": {
            "id": run_id,
            "metadata_file": str(metadata_path),
            "metadata_artifact": metadata_artifact,
            "metadata": metadata_document,
        },
        "manifest": manifest if isinstance(manifest, dict) else None,
        "artifacts": artifacts,
        "metrics": {"samples": sample_metrics, "resources": resource_metrics},
        "segment_conclusions": conclusions,
        "advisories": _advisories(sample_metrics, resource_metrics),
        "failures": failures,
    }


def evaluate(
    *,
    linux_dir: Path | str,
    windows_dir: Path | str,
    linux_run_id: str,
    windows_run_id: str,
    linux_run_metadata: Path | str,
    windows_run_metadata: Path | str,
    expected_sha: str,
) -> dict[str, object]:
    """联合验收同一 SHA 的双平台四小时压测产物与 run 元数据。"""

    failures: list[dict[str, object]] = []
    _expect(failures, isinstance(expected_sha, str) and SHA40.fullmatch(expected_sha) is not None,
            "expected_sha_invalid", "期望 SHA 必须是 40 位小写十六进制完整提交号")
    for name, value in (("linux_run_id", linux_run_id), ("windows_run_id", windows_run_id)):
        _expect(failures, isinstance(value, str) and RUN_ID.fullmatch(value) is not None,
                "run_id_invalid", f"{name} 必须是 GitHub 正整数运行 ID")
    _expect(failures, linux_run_id != windows_run_id, "run_ids_same",
            "Linux 与 Windows 必须使用不同的运行 ID", linux=linux_run_id, windows=windows_run_id)

    linux = inspect_platform("linux", Path(linux_dir), linux_run_id,
                             Path(linux_run_metadata), expected_sha)
    windows = inspect_platform("windows", Path(windows_dir), windows_run_id,
                               Path(windows_run_metadata), expected_sha)
    failures.extend({"platform": "linux", **item} for item in linux["failures"])
    failures.extend({"platform": "windows", **item} for item in windows["failures"])
    passed = not failures and linux["passed"] is True and windows["passed"] is True
    return {
        "schema_version": SCHEMA_VERSION,
        "kind": REPORT_KIND,
        "status": "passed" if passed else "failed",
        "passed": passed,
        "expected_sha": expected_sha,
        "run_ids": {"linux": linux_run_id, "windows": windows_run_id},
        "metric_policy": {"product_metrics": False, "message": METRIC_POLICY_MESSAGE},
        "linux": linux,
        "windows": windows,
        "failures": failures,
    }


class _CliError(Exception):
    pass


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> None:
        raise _CliError(message)


def main(argv: Sequence[str] | None = None) -> int:
    parser = _Parser(
        description="校验双平台四小时压测产物与 GitHub run 元数据并输出 JSON"
    )
    parser.add_argument("--linux-dir", required=True, type=Path)
    parser.add_argument("--linux-run-id", required=True)
    parser.add_argument("--linux-run-metadata", required=True, type=Path)
    parser.add_argument("--windows-dir", required=True, type=Path)
    parser.add_argument("--windows-run-id", required=True)
    parser.add_argument("--windows-run-metadata", required=True, type=Path)
    parser.add_argument("--expected-sha", required=True)
    parser.add_argument("--output", type=Path)
    try:
        args = parser.parse_args(argv)
    except _CliError as error:
        report = {
            "schema_version": SCHEMA_VERSION,
            "kind": REPORT_KIND,
            "status": "failed",
            "passed": False,
            "failures": [_failure("cli", str(error))],
        }
        sys.stdout.write(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
        return 2
    report = evaluate(
        linux_dir=args.linux_dir,
        windows_dir=args.windows_dir,
        linux_run_id=args.linux_run_id,
        windows_run_id=args.windows_run_id,
        linux_run_metadata=args.linux_run_metadata,
        windows_run_metadata=args.windows_run_metadata,
        expected_sha=args.expected_sha,
    )
    rendered = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if args.output:
        try:
            args.output.write_text(rendered, encoding="utf-8")
        except OSError as error:
            report = {
                **report,
                "status": "failed",
                "passed": False,
                "failures": [
                    *report["failures"],
                    _failure("output_write", f"无法写入报告 {args.output}：{error}"),
                ],
            }
            sys.stdout.write(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
            return 1
    sys.stdout.write(rendered)
    return 0 if report["passed"] is True else 1


if __name__ == "__main__":
    raise SystemExit(main())
