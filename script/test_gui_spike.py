"""GUI 回调统计的采样边界和缺测语义。"""
import io
from contextlib import redirect_stdout
from pathlib import Path
import tempfile
import unittest

from gui_spike import frame_percentiles, summarize


class GuiSamples(unittest.TestCase):
    def test_requires_300_positive_intervals_and_sorts_them(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "frames.txt"
            for stop in (299, 301):
                path.write_text("1\n" * stop)
                with self.assertRaises(ValueError):
                    frame_percentiles(path)
            path.write_text("0\n" + "1\n" * 299)
            with self.assertRaises(ValueError):
                frame_percentiles(path)
            path.write_text("\n".join(map(str, range(300, 0, -1))))
            self.assertEqual(frame_percentiles(path), (150, 285))

    def test_missing_gpu_is_not_zero_and_duplicate_samples_are_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            for i, cpu in enumerate((2, 90, 1), 1):
                run = Path(root) / f"run-{i}"
                run.mkdir()
                (run / "frames-us.txt").write_text("12000\n" * 300)
                status = "missing" if i == 2 else "measured"
                path = run / "samples.csv"
                path.write_text(
                    "sampleIndex,targetCpuPercentOfLogicalProcessors,targetWorkingSetBytes,"
                    "gpuTargetStatus,gpuTargetMaxEnginePercent\n"
                    + "".join(f"{j},{cpu},1048576,{status},0\n" for j in range(1, 11))
                )
            with redirect_stdout(io.StringIO()) as out:
                summarize(Path(root))
            self.assertIn("中位数 12.0 12.0 2.0 1.0 缺测", out.getvalue())
            path.write_text(path.read_text().replace("\n10,", "\n9,"))
            with self.assertRaises(ValueError):
                summarize(Path(root))


class MixedAcquisition(unittest.TestCase):
    def events(self):
        return [dict(tick=t, consumed=1, deadline_misses=0, interval_us=10000,
                     can_rx=600, can_hit=150, dto=134, poll_pairs=0,
                     verified=16 if t % 100 == 50 else 0,
                     burst_age_us=700 if t % 100 == 50 else 0)
                for t in range(200, 800)]

    def test_partial_last_odt_and_round_trip_pairs(self):
        from gui_mixed import verify

        events = self.events()
        self.assertEqual(verify(events, 1000, "daq")["dto"], 134)
        for event in events:
            event.update(dto=0, poll_pairs=400)
        self.assertEqual(verify(events, 1000, "poll")["poll_pairs"], 400)
        events[10]["poll_pairs"] = 800
        with self.assertRaises(ValueError):
            verify(events, 1000, "poll")

    def test_rejects_lost_samples_and_missing_readbacks(self):
        from gui_mixed import verify

        for key in ("verified", "can_hit", "consumed", "burst_age_us"):
            events = self.events()
            events[50][key] = 0
            with self.subTest(key=key), self.assertRaises(ValueError):
                verify(events, 1000, "daq")
        with self.assertRaises(ValueError):
            verify(self.events()[:-1], 1000, "daq")
