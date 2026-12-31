"""固定节拍 UDP 快照的窗口对账，不启动外部进程。"""

import unittest
from unittest.mock import Mock

from script_link import Reader, account_upstream


def reader_with(*chunks):
    reader = Reader.__new__(Reader)
    reader.buffer = b""
    pending = iter(chunks)

    def drain():
        reader.buffer += next(pending)

    reader.drain = Mock(side_effect=drain)
    return reader


class FixedRateStats(unittest.TestCase):
    def test_warmup_and_split_line_are_discarded(self):
        reader = reader_with(
            b"STATS sent=0 dropped=0 at_us=0\r\nSTATS sent=32 dropped=",
            b"0 at_us=1000\r\nSTATS sent=64 dropped=0 at_us=2000\r\n",
        )
        self.assertEqual(reader.fixed_stats(), (64, 0, 2000))

    def test_first_full_window_even_if_later_counts_look_better(self):
        reader = reader_with(
            b"STATS sent=316864 dropped=0 at_us=9902000\n"
            b"STATS sent=323168 dropped=0 at_us=10100000\n"
            b"STATS sent=329600 dropped=0 at_us=10300000\n"
        )
        end = reader.fixed_stats((0, 0, 0), 10)
        self.assertEqual(end, (323168, 0, 10100000))
        row = dict(seconds=10, sim_start_us=0, sim_end_us=end[2],
                   sim_sent=end[0], sim_dropped=end[1])
        self.assertEqual(account_upstream([row]), 32)
        self.assertEqual(row["upstream_expected"], 323200)
        self.assertEqual(row["upstream_missing"], 32)

    def test_snapshot_window_independent_of_python_clock(self):
        row = dict(seconds=10, sim_start_us=2000000, sim_end_us=12127000,
                   sim_sent=324063, sim_dropped=1)
        account_upstream([row])
        self.assertEqual(row["upstream_expected"], 324064)
        self.assertEqual(row["upstream_missing"], 0)

    def test_invalid_stats_rejected(self):
        for line in (b"STATS sent=64 dropped=0", b"STATS sent=32 dropped=0 at_us=",
                     b"STATS sent=64 dropped=1 at_us=1000",
                     b"STATS sent=0 dropped=1 at_us=2000",
                     b"STATS sent=64 dropped=0 at_us=2000"):
            with self.subTest(line=line), self.assertRaises(RuntimeError):
                reader_with(line + b"\n").fixed_stats((32, 1, 1000), 0.001)

    def test_default_cadence_keeps_legacy_stats(self):
        sent, dropped = reader_with(b"STATS sent=32000 dropped=0\n").last_stats()
        row = dict(seconds=1.001, sim_sent=sent, sim_dropped=dropped)
        account_upstream([row])
        self.assertEqual(row["upstream_missing"], 32)


if __name__ == "__main__":
    unittest.main()
