"""Regression tests for the offline Windows runtime measurements."""

import unittest

import perf_etw as gate


class WindowsTiming(unittest.TestCase):
    def setUp(self):
        self.masks = dict(daemon=3, sim=4, client=8, worker=16, recorder=16)

    def sample(self, version="base", index=1, tier="collect_only", start=0):
        etw = dict.fromkeys(gate.ERRORS, 0)
        etw.update(freq=1000, qpc_start=start, qpc_stop=start + 10000,
                   covered=list(range(5)), roles={})
        endpoints = [dict(qpc=qpc, processes={}) for qpc in (start, start + 10000)]
        for pid, (role, mask) in enumerate(self.masks.items(), 1):
            if (role == "worker" and tier != "script") or (role == "recorder" and tier != "record"):
                etw["roles"][role] = dict(pid=0, ticks=0, slices=0, by_cpu={})
                continue
            cores = [i for i in range(5) if mask & (1 << i)]
            etw["roles"][role] = dict(pid=pid, ticks=1000, slices=50, by_cpu={str(cores[0]): 1000})
            for i, sample in enumerate(endpoints):
                sample["processes"][role] = dict(pid=pid, cpu=cores, mask=mask, priority=0x8000,
                                                 cycles=i * 4000, cpu100ns=0)
        return dict(variant=version, round=index, tier=tier, etw=etw, win_samples=endpoints,
                    status="ok", sample_seconds=10, window=dict(requested_duration_seconds=10,
                                                               warmup_seconds=3),
                    counts=dict(sim_dropped=0, daemon_dropped_frames=0, daemon_received=320000,
                                sim_sent=320000, daemon_rate_fps=32000, sim_rate_fps=32000),
                    subscription=dict(gap_skipped=0, gap_notices=0, events=100, ended_early=False,
                                      error=None),
                    script=dict(consistent=True, events_gap=0, script_added_loss=0,
                                units_in=100, units_committed=100),
                    recording=dict(status="ok", output_exists=True, exit_code=0,
                                   stats=dict(received=30, written=30, dropped_backpressure=0,
                                              decode_errors=0)))

    def test_startup_uses_only_the_siblings_of_the_reserved_sim_core(self):
        cores = [[0, 6], [1, 7], [2, 8]]
        self.assertEqual(gate.sim_startup_mask(cores, 4), 4 | 256)
        with self.assertRaises(ValueError):
            gate.sim_startup_mask(cores, 5)
        with self.assertRaises(ValueError):
            gate.sim_startup_mask(cores, 16)

    def test_only_scheduling_time_enters_cpu_ratios(self):
        row = self.sample(tier="record")
        data = gate.measure(row, self.masks, 10)
        self.assertEqual([data[k] for k in gate.CPU], [10, 20, 40])
        self.assertEqual(data["process_time_percent"], 0)
        self.assertEqual(gate.measure(self.sample(tier="script"), self.masks, 10)[gate.CPU[1]], 30)

    def test_bad_trace_is_never_a_pass(self):
        for key in gate.ERRORS:
            row = self.sample()
            row["etw"][key] = 1
            with self.assertRaises(ValueError):
                gate.measure(row, self.masks, 10)
        for field, value in (("pid", 44), ("ticks", 0), ("by_cpu", {"2": 1000})):
            row = self.sample()
            row["etw"]["roles"]["daemon"][field] = value
            with self.assertRaises(ValueError):
                gate.measure(row, self.masks, 10)
        row = self.sample()
        row["etw"]["covered"].remove(1)
        with self.assertRaises(ValueError):
            gate.measure(row, self.masks, 10)

    def test_paired_matrix_requires_every_window_and_no_loss(self):
        keys = [(v, i, t) for i in gate.ROUNDS for v in gate.VERSIONS for t in gate.TIERS]
        rows = [self.sample(*key, start=j * 11000) for j, key in enumerate(keys)]
        result = gate.evaluate(rows, self.masks, 10)
        self.assertTrue(result["passed"])
        self.assertEqual(result["increments"]["current"]["script"][gate.CPU[1]], [10] * 5)
        for wrong in (rows[:-1], rows[::-1], rows[:3] + [rows[2]] + rows[4:]):
            with self.assertRaises(ValueError):
                gate.evaluate(wrong, self.masks, 10)
        rows[-1]["recording"]["stats"]["written"] -= 1
        with self.assertRaises(ValueError):
            gate.evaluate(rows, self.masks, 10)

    def test_stable_underload_and_mismatched_endpoints_are_invalid(self):
        for received in (10000, 320000):
            row = self.sample()
            row["counts"].update(sim_sent=10000, sim_rate_fps=1000,
                                 daemon_received=received, daemon_rate_fps=received / 10)
            with self.assertRaises(ValueError):
                gate.measure(row, self.masks, 10)
        row = self.sample()
        row["counts"].update(daemon_received=10000, daemon_rate_fps=1000)
        with self.assertRaises(ValueError):
            gate.measure(row, self.masks, 10)

    def test_fixture_and_version_digests(self):
        paths = dict.fromkeys(("perf_udp.exe", "rec26.exe", "link-adapter.lua", "tmp/matrix.py",
                               "script/script_link.py"), "a" * 64)
        for version in gate.VERSIONS:
            for name in ("COMMIT", "openape.exe", "openaped.exe", "openape-script-worker.exe",
                         "SHA256SUMS"):
                paths[f"{version}/{name}"] = "b" * 64
        with self.assertRaises(ValueError):
            gate.check_inputs(dict(paths=paths))
        paths["current/COMMIT"] = "c" * 64
        gate.check_inputs(dict(paths=paths))
        paths["rec26.exe"] = ""
        with self.assertRaises(ValueError):
            gate.check_inputs(dict(paths=paths))

    def test_fixed_matrix_decodes_gap_and_script_loss(self):
        from perf_fixed import matrix
        self.assertEqual(matrix.TIERS, gate.TIERS)
        self.assertEqual((matrix.FRAMES_PER_TICK, matrix.EVENT_PERIOD_US), (32, 1000))
        event = bytearray(b"\x60\x07\x9a\x01\x07\x0a\x03gap\x10\x02")
        self.assertEqual(matrix._parse_event(event, 0, len(event)), (7, 19, True, "gap", 2))
        start = dict(events_seen=0, events_gap=0, batches=0, units_in=0, units_committed=0, counters={})
        end = dict(start, units_in=8, units_committed=5, latency={}, cross_tick_ratio=0,
                   consistent=False, last_batch=1, intents=[])
        self.assertEqual(matrix.script_delta(start, end)["script_added_loss"], 3)

    def test_fixed_capture_rejects_replaced_tools(self):
        import tempfile
        from pathlib import Path
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture"
            path.write_bytes(b"fixed")
            inputs = {"paths":{"fixture":gate.digest(path)}}
            gate.verify_files(inputs,{"fixture":path})
            path.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError,"fixture"):
                gate.verify_files(inputs,{"fixture":path})

    def test_thresholds_and_direction(self):
        for series, expected in (([115] * 5, "pass"), ([110, 111, 110, 110, 110], "pass"),
                                 ([100, 111, 100, 100, 100], "noise"),
                                 ([115, 116, 115, 116, 115], "retest"),
                                 ([115, 116, 116, 115, 115], "regression")):
            self.assertEqual(gate.compare([100] * 5, series)["decision"], expected)
        self.assertEqual(gate.compare([120] * 5, [100] * 5, rate=True)["decision"], "regression")
        for bad in (0, float("nan"), float("inf"), -1):
            with self.assertRaises(ValueError):
                gate.compare([100] * 5, [bad] * 5)


if __name__ == "__main__":
    unittest.main()
