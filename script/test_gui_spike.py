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
