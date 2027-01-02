"""stress_report.py 的纯标准库验收测试。"""

from __future__ import annotations

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import stress_report


SHA = "a" * 40
LINUX_BINARY = "b" * 64
WINDOWS_BINARY = "c" * 64
LINUX_RUN_ID = "1001"
WINDOWS_RUN_ID = "1002"
MISSING = object()


def manifest(platform: str) -> dict[str, object]:
    return {
        "sha": SHA,
        "platform": platform,
        "seconds": 14400,
        "binary_sha256": LINUX_BINARY if platform == "linux" else WINDOWS_BINARY,
        "daq": 600,
        "can": 100,
        "transport": "XCP UDP headered, one datagram per tick",
        "can_source": "in-memory DBC",
    }


def run_metadata(platform: str, run_id: str) -> dict[str, object]:
    name, path = stress_report.WORKFLOWS[platform]
    return {
        "id": int(run_id),
        "name": name,
        "path": path,
        "event": "workflow_dispatch",
        "status": "completed",
        "conclusion": "success",
        "head_sha": SHA,
        "run_number": 42,
        "run_attempt": 1,
        "html_url": f"https://github.com/example/openape/actions/runs/{run_id}",
    }


def sample_rows() -> list[dict[str, int]]:
    rows: list[dict[str, int]] = []
    cumulative = 0
    for _name, start, end, _hz, segment_rows in stress_report.PHASES:
        for index in range(start, end):
            cumulative += segment_rows
            rows.append(
                {
                    "rows": cumulative,
                    "elapsed_us": (index + 1) * 60_000_000,
                    "window_rows": segment_rows,
                    "p99_us_upper_bound": 20_000,
                    "max_us": 40_000,
                    "peak_sampled_backlog": 12,
                    "lost": 0,
                }
            )
    cumulative += 1
    rows.append(
        {
            "rows": cumulative,
            "elapsed_us": 14400 * 1_000_000,
            "window_rows": 1,
            "p99_us_upper_bound": 20_000,
            "max_us": 20_000,
            "peak_sampled_backlog": 0,
            "lost": 0,
        }
    )
    return rows


def summary(rows: list[dict[str, int]]) -> dict[str, object]:
    return {
        "verified": True,
        "rows": rows[-1]["rows"],
        "bursts": 240,
        "recoveries": 240,
        "audit": 6720,
        "mf4_segments": 241,
    }


def resources() -> list[tuple[int, int, int]]:
    return [
        (
            (index + 1) * 10_000,
            (index + 1) * 1_600,
            20_000_000 + index * 128,
        )
        for index in range(1440)
    ]


def write_platform(root: Path, platform: str) -> None:
    root.mkdir(parents=True, exist_ok=True)
    rows = sample_rows()
    records = [*rows, summary(rows)]
    (root / "manifest.json").write_text(
        json.dumps(manifest(platform), sort_keys=True),
        encoding="utf-8",
    )
    (root / "samples.jsonl").write_text(
        "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in records),
        encoding="utf-8",
    )
    (root / "resources.csv").write_text(
        "elapsed_ms,cpu_ms,rss_bytes\n"
        + "".join(
            f"{elapsed},{cpu},{rss}\n" for elapsed, cpu, rss in resources()
        ),
        encoding="utf-8",
    )


def write_json(path: Path, value: object) -> None:
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")


def read_records(root: Path) -> list[dict[str, object]]:
    return [
        json.loads(line)
        for line in (root / "samples.jsonl").read_text(encoding="utf-8").splitlines()
    ]


def write_records(root: Path, records: list[dict[str, object]]) -> None:
    (root / "samples.jsonl").write_text(
        "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in records),
        encoding="utf-8",
    )


def read_resources(root: Path) -> list[list[int]]:
    lines = (root / "resources.csv").read_text(encoding="utf-8").splitlines()
    return [[int(value) for value in line.split(",")] for line in lines[1:]]


def write_resources(root: Path, rows: list[list[int]]) -> None:
    (root / "resources.csv").write_text(
        "elapsed_ms,cpu_ms,rss_bytes\n"
        + "".join(f"{elapsed},{cpu},{rss}\n" for elapsed, cpu, rss in rows),
        encoding="utf-8",
    )


class StressReportTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.base = Path(self.temp.name)
        self.linux = self.base / "linux"
        self.windows = self.base / "windows"
        write_platform(self.linux, "linux")
        write_platform(self.windows, "windows")
        self.linux_metadata = self.base / "linux-run.json"
        self.windows_metadata = self.base / "windows-run.json"
        write_json(self.linux_metadata, run_metadata("linux", LINUX_RUN_ID))
        write_json(self.windows_metadata, run_metadata("windows", WINDOWS_RUN_ID))

    def tearDown(self) -> None:
        self.temp.cleanup()

    def evaluate(
        self,
        *,
        linux_run_id: str = LINUX_RUN_ID,
        windows_run_id: str = WINDOWS_RUN_ID,
    ) -> dict[str, object]:
        return stress_report.evaluate(
            linux_dir=self.linux,
            windows_dir=self.windows,
            linux_run_id=linux_run_id,
            windows_run_id=windows_run_id,
            linux_run_metadata=self.linux_metadata,
            windows_run_metadata=self.windows_metadata,
            expected_sha=SHA,
        )

    def test_complete_real_shape_passes_and_reports_raw_metrics(self) -> None:
        report = self.evaluate()

        self.assertTrue(report["passed"], report["failures"])
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["failures"], [])
        self.assertEqual(report["run_ids"], {"linux": "1001", "windows": "1002"})
        self.assertFalse(report["metric_policy"]["product_metrics"])
        self.assertEqual(report["linux"]["metrics"]["samples"]["segment_count"], 241)
        self.assertEqual(report["linux"]["metrics"]["samples"]["segment_rows"], 1_622_001)
        self.assertEqual(report["linux"]["metrics"]["samples"]["expected_total_rows"], 1_622_001)
        self.assertEqual(report["linux"]["metrics"]["samples"]["summary"]["audit"], 6720)
        self.assertEqual(report["linux"]["metrics"]["resources"]["sample_count"], 1440)
        self.assertEqual(
            report["windows"]["metrics"]["resources"]["cpu_average_percent"],
            16.0,
        )
        self.assertEqual(len(report["linux"]["segment_conclusions"]), 241)
        self.assertEqual(report["linux"]["run"]["metadata"]["id"], 1001)
        self.assertTrue(
            all(item["product_metric"] is False for item in report["linux"]["advisories"])
        )

    def test_accepts_real_boundary_row_and_elapsed_variation(self) -> None:
        records = read_records(self.linux)
        for index in range(120, 210):
            records[index]["window_rows"] = 7800
            records[index]["rows"] = records[index - 1]["rows"] + 7800
            records[index]["elapsed_us"] = (index + 1) * 60_000_000 + 8_000
        records[120]["window_rows"] = 7801
        records[120]["rows"] = records[119]["rows"] + 7801
        for index in range(121, 241):
            records[index]["rows"] = records[index - 1]["rows"] + records[index]["window_rows"]
        records[240]["elapsed_us"] = records[239]["elapsed_us"]
        records[241]["rows"] = records[240]["rows"]
        write_records(self.linux, records)

        report = self.evaluate()

        self.assertTrue(report["passed"], report["failures"])

    def test_accepts_real_terminal_p99_rounded_up_to_100us(self) -> None:
        for platform, max_us, p99_us in (
            ("linux", 8272, 8300),
            ("windows", 12220, 12300),
        ):
            with self.subTest(platform=platform, max_us=max_us):
                write_platform(self.linux, "linux")
                write_platform(self.windows, "windows")
                root = self.linux if platform == "linux" else self.windows
                records = read_records(root)
                records[-2].update(max_us=max_us, p99_us_upper_bound=p99_us)
                write_records(root, records)

                report = self.evaluate()

                self.assertTrue(report["passed"], report["failures"])

    def test_rejects_real_terminal_p99_crossing_100us_bucket(self) -> None:
        for platform, max_us, p99_us in (
            ("linux", 8272, 8200),
            ("windows", 12220, 12400),
        ):
            with self.subTest(platform=platform, max_us=max_us):
                write_platform(self.linux, "linux")
                write_platform(self.windows, "windows")
                root = self.linux if platform == "linux" else self.windows
                records = read_records(root)
                records[-2].update(max_us=max_us, p99_us_upper_bound=p99_us)
                write_records(root, records)

                report = self.evaluate()

                self.assertFalse(report["passed"])

    def test_rejects_short_run_even_with_consistent_summary(self) -> None:
        records = read_records(self.windows)
        short_rows = records[:16]
        summary_row = copy.deepcopy(records[-1])
        summary_row.update(
            rows=short_rows[-1]["rows"],
            bursts=2,
            recoveries=2,
            audit=56,
            mf4_segments=16,
        )
        write_records(self.windows, [*short_rows, summary_row])

        report = self.evaluate()

        self.assertFalse(report["passed"])
        codes = {item["code"] for item in report["failures"]}
        self.assertIn("segment_count", codes)
        self.assertIn("summary_bursts", codes)
        self.assertIn("summary_mf4_segments_expected", codes)

    def test_rejects_missing_or_mismatched_manifest_fields(self) -> None:
        data = manifest("linux")
        data["sha"] = "d" * 40
        del data["daq"]
        data["platform"] = "windows"
        write_json(self.linux / "manifest.json", data)

        report = self.evaluate()

        self.assertFalse(report["passed"])
        codes = {item["code"] for item in report["failures"]}
        self.assertIn("manifest_missing_fields", codes)
        self.assertIn("manifest_sha_mismatch", codes)
        self.assertIn("manifest_platform_mismatch", codes)

    def test_rejects_manifest_wrong_duration_and_workload(self) -> None:
        data = manifest("linux")
        data.update(seconds=62, daq=599, can=99, transport="split", can_source="raw")
        write_json(self.linux / "manifest.json", data)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        for code in (
            "manifest_duration",
            "manifest_daq",
            "manifest_can",
            "manifest_transport",
            "manifest_can_source",
        ):
            self.assertIn(code, codes)

    def test_rejects_missing_segment_field(self) -> None:
        records = read_records(self.linux)
        del records[3]["p99_us_upper_bound"]
        write_records(self.linux, records)

        report = self.evaluate()

        self.assertFalse(report["passed"])
        self.assertIn("samples_schema", {item["code"] for item in report["failures"]})

    def test_rejects_cumulative_row_and_phase_count_tampering(self) -> None:
        records = read_records(self.linux)
        records[2]["rows"] += 1
        records[130]["window_rows"] = 6000
        write_records(self.linux, records)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("segment_cumulative_rows", codes)
        self.assertIn("segment_frequency_rows", codes)

    def test_rejects_wrong_segment_duration_and_frequency(self) -> None:
        records = read_records(self.windows)
        records[10]["elapsed_us"] = 11 * 60_000_000 + 2_000_000
        write_records(self.windows, records)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("segment_elapsed_boundary", codes)
        self.assertIn("segment_duration", codes)
        self.assertIn("segment_frequency", codes)

    def test_rejects_lost_and_impossible_p99_above_max(self) -> None:
        records = read_records(self.linux)
        records[5]["lost"] = 1
        records[7]["p99_us_upper_bound"] = 30_000
        records[7]["max_us"] = 20_000
        write_records(self.linux, records)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("lost", codes)
        self.assertIn("p99_above_max", codes)

    def test_performance_values_only_produce_advisories(self) -> None:
        records = read_records(self.linux)
        records[8]["p99_us_upper_bound"] = 300_000
        records[8]["max_us"] = 5_100_000
        records[9]["peak_sampled_backlog"] = 5000
        write_records(self.linux, records)

        rows = read_resources(self.windows)
        for index, row in enumerate(rows):
            row[1] = row[0] * 10
            row[2] = (
                20 * 1024 * 1024
                if index == 0
                else 2 * 1024 * 1024 * 1024
            )
        write_resources(self.windows, rows)

        report = self.evaluate()

        self.assertTrue(report["passed"], report["failures"])
        linux_codes = {
            item["code"] for item in report["linux"]["advisories"]
        }
        windows_codes = {
            item["code"] for item in report["windows"]["advisories"]
        }
        self.assertIn("p99_observation", linux_codes)
        self.assertIn("max_latency_observation", linux_codes)
        self.assertIn("backlog_observation", linux_codes)
        self.assertIn("cpu_high_observation", windows_codes)
        self.assertIn("rss_peak_observation_high", windows_codes)
        self.assertIn("rss_growth_observation", windows_codes)
        self.assertEqual(
            report["windows"]["metrics"]["resources"]["cpu_average_percent"],
            1000.0,
        )
        self.assertEqual(
            report["windows"]["metrics"]["resources"]["rss_peak_bytes"],
            2 * 1024 * 1024 * 1024,
        )

    def test_rejects_audit_and_burst_consistency_errors(self) -> None:
        records = read_records(self.windows)
        records[-1].update(bursts=239, recoveries=239, audit=6690)
        write_records(self.windows, records)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("summary_bursts", codes)
        self.assertIn("summary_recoveries", codes)
        self.assertIn("summary_audit_relation", codes)
        self.assertIn("summary_audit", codes)

    def test_rejects_missing_terminal_segment(self) -> None:
        records = read_records(self.linux)
        write_records(self.linux, records[:-2] + [records[-1]])

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("segment_count", codes)
        self.assertIn("summary_mf4_segments", codes)

    def test_rejects_resource_shortage_and_nonphysical_order(self) -> None:
        rows = read_resources(self.linux)
        write_resources(self.linux, rows[:1399])

        report = self.evaluate()
        codes = {item["code"] for item in report["failures"]}
        self.assertIn("resource_sample_count", codes)
        self.assertIn("resource_span", codes)

        rows = read_resources(self.windows)
        rows[20][0] = rows[19][0]
        rows[30][1] = rows[29][1] - 1
        rows[40][2] = 0
        write_resources(self.windows, rows)
        report = self.evaluate()
        codes = {item["code"] for item in report["failures"]}
        self.assertIn("resource_elapsed_order", codes)
        self.assertIn("resource_cpu_order", codes)
        self.assertIn("resource_rss_nonpositive", codes)

    def test_rejects_resource_cadence_faster_than_action_sampler(self) -> None:
        rows = read_resources(self.linux)
        for row in rows:
            row[0] //= 2
        write_resources(self.linux, rows)

        report = self.evaluate()

        codes = {item["code"] for item in report["failures"]}
        self.assertIn("resource_first_elapsed", codes)
        self.assertIn("resource_cadence", codes)

    def test_rejects_run_metadata_failure_cancel_and_identity_changes(self) -> None:
        cases = (
            ("conclusion", "failure", "run_metadata_conclusion"),
            ("conclusion", "cancelled", "run_metadata_conclusion"),
            ("status", "in_progress", "run_metadata_status"),
            ("event", "push", "run_metadata_event"),
            ("head_sha", "d" * 40, "run_metadata_head_sha"),
            ("path", ".github/workflows/ci.yml", "run_metadata_workflow_path"),
            ("name", "CI", "run_metadata_workflow_name"),
            ("id", 9999, "run_metadata_id_mismatch"),
        )
        original = run_metadata("windows", WINDOWS_RUN_ID)
        for field, value, code in cases:
            with self.subTest(field=field, value=value):
                data = copy.deepcopy(original)
                data[field] = value
                write_json(self.windows_metadata, data)
                report = self.evaluate()
                self.assertFalse(report["passed"])
                self.assertIn(
                    code,
                    {item["code"] for item in report["failures"]},
                )

    def test_rejects_missing_run_metadata_field_and_symlink(self) -> None:
        data = run_metadata("linux", LINUX_RUN_ID)
        del data["conclusion"]
        write_json(self.linux_metadata, data)

        report = self.evaluate()
        self.assertIn(
            "run_metadata_missing_fields",
            {item["code"] for item in report["failures"]},
        )

        self.linux_metadata.unlink()
        self.linux_metadata.symlink_to(self.windows_metadata)
        report = self.evaluate()
        self.assertIn(
            "run_metadata_file",
            {item["code"] for item in report["failures"]},
        )

    def test_rejects_equal_run_ids(self) -> None:
        write_json(self.windows_metadata, run_metadata("windows", LINUX_RUN_ID))

        report = self.evaluate(windows_run_id=LINUX_RUN_ID)

        self.assertFalse(report["passed"])
        self.assertIn(
            "run_ids_same",
            {item["code"] for item in report["failures"]},
        )

    def test_rejects_duplicate_json_fields_and_artifact_symlink(self) -> None:
        text = (self.linux / "manifest.json").read_text(encoding="utf-8")
        (self.linux / "manifest.json").write_text(
            text[:-1] + ',"daq":600}',
            encoding="utf-8",
        )

        report = self.evaluate()
        self.assertIn(
            "manifest_invalid_json",
            {item["code"] for item in report["failures"]},
        )

        (self.windows / "resources.csv").unlink()
        (self.windows / "resources.csv").symlink_to(self.linux / "resources.csv")
        report = self.evaluate()
        self.assertIn(
            "artifact_file",
            {item["code"] for item in report["failures"]},
        )

    def test_cli_requires_metadata_and_emits_json(self) -> None:
        script = Path(stress_report.__file__)
        output = self.base / "report.json"
        command = [
            sys.executable,
            "-B",
            str(script),
            "--linux-dir",
            str(self.linux),
            "--linux-run-id",
            LINUX_RUN_ID,
            "--linux-run-metadata",
            str(self.linux_metadata),
            "--windows-dir",
            str(self.windows),
            "--windows-run-id",
            WINDOWS_RUN_ID,
            "--windows-run-metadata",
            str(self.windows_metadata),
            "--expected-sha",
            SHA,
            "--output",
            str(output),
        ]
        completed = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        report = json.loads(completed.stdout)
        self.assertTrue(report["passed"])
        self.assertEqual(json.loads(output.read_text(encoding="utf-8")), report)

        write_json(self.windows_metadata, run_metadata("windows", WINDOWS_RUN_ID) | {"conclusion": "cancelled"})
        completed = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(completed.returncode, 1)
        report = json.loads(completed.stdout)
        self.assertFalse(report["passed"])

        completed = subprocess.run(
            [sys.executable, "-B", str(script)],
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(completed.returncode, 2)
        report = json.loads(completed.stdout)
        self.assertFalse(report["passed"])
        self.assertIn("cli", {item["code"] for item in report["failures"]})


if __name__ == "__main__":
    unittest.main()
