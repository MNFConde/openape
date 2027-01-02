import ctypes as c
import json
import subprocess as sp

k = c.WinDLL("kernel32")


def qpc():
    x = c.c_longlong()
    if not k.QueryPerformanceCounter(c.byref(x)):
        raise OSError()
    return x.value


class Trace:
    def __init__(self, root):
        self.root = root
        self.etl = root / "switch.etl"
        self.exe = root / "switch.exe"

    def __enter__(self):
        assert not self.etl.exists()
        self.p = sp.Popen(
            [self.exe, self.etl], cwd=self.root, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, text=True
        )
        ready = self.p.stdout.readline()
        if not ready.startswith("READY "):
            raise RuntimeError((ready, self.p.communicate()))
        self.freq = int(ready.split()[1])
        return self

    def read(self, a, b, pids):
        assert len(pids) == 5
        out, err = self.p.communicate(" ".join(map(str, [a, b, *pids])) + "\n", timeout=45)
        if self.p.returncode:
            raise RuntimeError((self.p.returncode, err, out))
        data = json.loads(out)
        data["etl_bytes"] = self.etl.stat().st_size
        for r in data["roles"]:
            r["cpu"] = r["ticks"] * 100 / (b - a)
        return data

    def __exit__(self, *args):
        if self.p.poll() == None:
            self.p.communicate("cancel\n", timeout=30)
        self.etl.unlink(missing_ok=True)
