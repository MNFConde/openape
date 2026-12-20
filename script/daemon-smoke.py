"""启动真实 daemon 并验证健康端点，不依赖硬件或厂商 DLL。"""

import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def main():
    binary = ROOT / os.getenv("CARGO_TARGET_DIR", "target") / "debug" / (
        "openaped.exe" if os.name == "nt" else "openaped"
    )
    (ROOT / "tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as state:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{sock.getsockname()[1]}"
        proc = subprocess.Popen(
            [binary, "--listen", address, "--state-dir", state], cwd=ROOT
        )
        try:
            deadline = time.monotonic() + 20
            http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            while time.monotonic() < deadline:
                if proc.poll() is not None:
                    raise RuntimeError(f"daemon 提前退出，退出码 {proc.returncode}")
                try:
                    with http.open(f"http://{address}/healthz", timeout=1) as response:
                        if response.status != 200 or response.read() != b"ok\n":
                            raise RuntimeError("健康端点响应不符合契约")
                    print("daemon 健康检查通过")
                    return
                except OSError:
                    time.sleep(0.1)
            raise TimeoutError("等待 daemon 启动超时")
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


if __name__ == "__main__":
    main()
