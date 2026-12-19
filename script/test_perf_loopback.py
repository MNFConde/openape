"""在回环上验证 Linux 套接字丢包测量，无需 daemon 或外部硬件。"""

import os
import runpy
import socket
import sys
import unittest
from pathlib import Path

udp_drops = runpy.run_path(str(Path(__file__).with_name("perf-loopback.py")))["udp_drops"]


@unittest.skipUnless(sys.platform == "linux", "依赖 Linux /proc")
class LoopbackDrops(unittest.TestCase):
    def test_overflow_and_ambiguous_sockets(self):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2048)
            sock.bind(("127.0.0.1", 0))
            self.assertEqual(udp_drops(os.getpid()), 0)
            for _ in range(256):
                sock.sendto(bytes(512), sock.getsockname())
            self.assertGreater(udp_drops(os.getpid()), 0)
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as other:
                other.bind(("127.0.0.1", 0))
                with self.assertRaises(RuntimeError):
                    udp_drops(os.getpid())
        with self.assertRaises(RuntimeError):
            udp_drops(os.getpid())
