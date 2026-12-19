"""性能门的判定规则与 Criterion 输出约束。"""

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("gate", Path(__file__).with_name("perf-gate.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class PerformanceGate(unittest.TestCase):
    def samples(self, times):
        return [{"baseline": dict.fromkeys(gate.CASES, 100),
                 "current": dict.fromkeys(gate.CASES, value)} for value in times]

    def test_tolerance_and_consecutive_slowdown(self):
        self.assertEqual(gate.evaluate(self.samples([115, 114, 115]), False), 0)
        self.assertEqual(gate.evaluate(self.samples([114, 116, 116]), False), 21)
        self.assertEqual(gate.evaluate(self.samples([116, 116, 114]), True), 21)

    def test_noise_and_isolated_slowdown_need_confirmation(self):
        for times in ([116, 114, 116], [90, 104, 102], [140, 120, 130]):
            self.assertEqual(gate.evaluate(self.samples(times), False), 20)
            self.assertEqual(gate.evaluate(self.samples(times), True), 22)

    def test_missing_round_or_case_cannot_pass(self):
        with self.assertRaises(ValueError):
            gate.evaluate([], False)
        rounds = self.samples([100] * 3)
        rounds[1]["current"].popitem()
        with self.assertRaises(KeyError):
            gate.evaluate(rounds, False)

    def test_incomplete_nonfinite_and_symlink_data(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            with self.assertRaises(ValueError):
                gate.estimates(root)
            for case in gate.CASES:
                path = root / case / "new" / "estimates.json"
                path.parent.mkdir(parents=True)
                path.write_text('{"median":{"point_estimate":42}}')
            self.assertEqual(gate.estimates(root), dict.fromkeys(gate.CASES, 42))
            for invalid in (0, -1, True, None, float("nan"), float("inf")):
                path.write_text(json.dumps({"median": {"point_estimate": invalid}}))
                with self.assertRaises(ValueError):
                    gate.estimates(root)
            path.unlink()
            path.symlink_to(root / "other")
            with self.assertRaises(ValueError):
                gate.estimates(root)

    def test_alternating_order_and_report(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "report.json"
            base = Path(directory).resolve()
            args = ["gate", "nightly", "--baseline", directory, "--report", str(report)]
            with patch("sys.argv", args), patch.object(gate.subprocess, "check_output", return_value="version"), \
                    patch.object(gate, "sample", return_value=dict.fromkeys(gate.CASES, 1)) as measure:
                self.assertEqual(gate.main(), 0)
                self.assertEqual([call.args[0] for call in measure.call_args_list],
                                 [base, gate.ROOT, gate.ROOT, base, base, gate.ROOT])
                self.assertEqual(len(json.loads(report.read_text())["rounds"]), 3)
