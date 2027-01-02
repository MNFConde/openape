"""Windows fixed host. Run only with trusted local packages and fixture executables."""

import argparse
import contextlib
import ctypes as c
import json
import os
import shutil
import struct
import subprocess as sp
import sys
import tempfile
import time
import traceback
from ctypes import wintypes as w
from pathlib import Path
from types import SimpleNamespace as NS

import perf_etw
from perf_etw import digest as sha
from perf_fixed.timing import Trace, qpc

here = Path(__file__).resolve().parent
repo = here.parent
k = c.WinDLL("kernel32", use_last_error=True)
d = w.DWORD
u = c.c_uint64
h = w.HANDLE
ptr = c.byref


def fn(name, restype, *argtypes):
    f = getattr(k, name)
    f.restype = restype
    f.argtypes = argtypes
    return f


def ok(x):
    if not x:
        raise c.WinError(c.get_last_error())
    return x


def topology():
    info = fn("GetLogicalProcessorInformationEx", d, d, c.c_void_p, c.POINTER(d))
    n = d()
    info(0, None, ptr(n))
    buf = c.create_string_buffer(n.value)
    ok(info(0, buf, ptr(n)))
    sets = []
    i = 0
    while i < n.value:
        rel, size = struct.unpack_from("<II", buf, i)
        assert rel == 0 and size >= 48
        groupcount, mask, group = struct.unpack_from("<HQH", buf, i + 30)
        assert groupcount == 1 and group == 0
        sets.append([j for j in range(64) if mask >> j & 1])
        i += size
    return sets


cores = topology()
print("physical cores:", cores, flush=True)
assert len(cores) == 6 and all(len(a) == 2 for a in cores)
pin = {
    role: cores[i][0] for i, role in enumerate(["free", "client", "sim", "daemon", "recorder", "worker"])
}
pin["recorder"] = pin["worker"]  # mutually exclusive
mask = {role: 1 << cpu for role, cpu in pin.items()}
mask["daemon"] |= 1 << cores[4][0]
startup_mask = perf_etw.sim_startup_mask(cores, mask["sim"])
openproc = fn("OpenProcess", h, d, d, d)
close = fn("CloseHandle", d, h)
setmask = fn("SetProcessAffinityMask", d, h, u)
getmask = fn("GetProcessAffinityMask", d, h, c.POINTER(u), c.POINTER(u))
setprio = fn("SetPriorityClass", d, h, d)
getprio = fn("GetPriorityClass", d, h)
gettime = fn("GetProcessTimes", d, h, *([c.POINTER(u)] * 4))
cycles = fn("QueryProcessCycleTime", d, h, c.POINTER(u))


@contextlib.contextmanager
def handle(pid):
    p = ok(openproc(0x1200, 0, pid))
    try:
        yield p
    finally:
        close(p)


def bind(pid, role, *, startup=False):
    with handle(pid) as p:
        ok(setmask(p, startup_mask if startup else mask[role]))
        ok(setprio(p, 0x8000))


def stats(pid, role):
    with handle(pid) as p:
        a, b, user, kernel, start, end, cyc = [u() for _ in range(7)]
        ok(getmask(p, ptr(a), ptr(b)))
        assert a.value == mask[role] and getprio(p) == 0x8000, (pid, role, a.value, getprio(p))
        ok(gettime(p, ptr(start), ptr(end), ptr(kernel), ptr(user)))
        ok(cycles(p, ptr(cyc)))
        return dict(
            pid=pid,
            cpu=[j for j in range(12) if mask[role] >> j & 1],
            mask=a.value,
            priority=getprio(p),
            cpu100ns=kernel.value + user.value,
            cycles=cyc.value,
        )


class Entry(c.Structure):
    _fields_ = [
        ("size", d),
        ("usage", d),
        ("pid", d),
        ("heap", u),
        ("module", d),
        ("threads", d),
        ("parent", d),
        ("baseprio", c.c_long),
        ("flags", d),
        ("name", c.c_wchar * 260),
    ]


snapshot = fn("CreateToolhelp32Snapshot", h, d, d)
first = fn("Process32FirstW", d, h, c.POINTER(Entry))
nxt = fn("Process32NextW", d, h, c.POINTER(Entry))


def processes():
    q = snapshot(2, 0)
    assert q and q != h(-1).value
    try:
        x = Entry()
        x.size = c.sizeof(x)
        ret = ok(first(q, ptr(x)))
        rows = []
        while ret:
            rows.append((x.name.lower(), x.pid, x.parent))
            ret = nxt(q, ptr(x))
        return rows
    finally:
        close(q)


def worker(daemon):
    return [
        pid
        for name, pid, parent in processes()
        if parent == daemon and name == "openape-script-worker.exe"
    ]


def host():
    a, b, e = u(), u(), u()
    ok(k.GetSystemTimes(ptr(a), ptr(b), ptr(e)))
    return [a.value, b.value + e.value]


def save(p, v):
    t = p.with_suffix(".tmp")
    t.write_text(json.dumps(v, indent=2, ensure_ascii=False), encoding="utf8")
    t.replace(p)


def setup(root, options):
    paths = {
        "script/script_link.py": here / "script_link.py",
        "tmp/matrix.py": here / "perf_fixed/matrix.py",
        "perf_udp.exe": options.tools / "perf_udp.exe",
        "rec26.exe": options.tools / "rec26.exe",
        "switch.exe": options.tools / "switch.exe",
        "link-adapter.lua": repo / "fixtures/script-tasks/link-adapter.lua",
    }
    for v, p in [("base", options.base), ("current", options.current)]:
        manifest = {
            line.split("  ", 1)[1]: line.split("  ", 1)[0]
            for line in (p / "SHA256SUMS").read_text().splitlines()
        }
        for f in ["COMMIT", "openape.exe", "openaped.exe", "openape-script-worker.exe", "SHA256SUMS"]:
            if f != "SHA256SUMS":
                assert sha(p / f) == manifest[f], f
            paths[v + "/" + f] = p / f
    hashes = {}
    for rel, path in paths.items():
        dest = root / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, dest)
        hashes[rel] = sha(dest)
    perf_etw.verify_files({"paths": hashes}, paths)
    perf_etw.check_inputs({"paths": hashes})
    return hashes


def capture_window(root, dest, runtime, args, tier, i, ver):
    """只重试未开始采样的启动失败。写出原始窗口后复用离线门判定。"""
    duration = args.duration
    marks = runtime.marks
    etw = None
    for attempt in range(1, 4):
        marks.clear()
        with Trace(root) as tr:
            row = runtime.measure_tier(tier, i, args, args.out, runtime)
            if len(marks) == 2:
                procs = marks[0]["processes"]
                keys = ["daemon", "sim", "worker", "recorder", "client"]
                etw = tr.read(
                    marks[0]["qpc"],
                    marks[1]["qpc"],
                    [procs.get(k, {}).get("pid", 0) for k in keys],
                )
                etw["roles"] = dict(zip(keys, etw["roles"]))
                print(
                    "etw",
                    round(etw["roles"]["daemon"]["cpu"], 4),
                    etw["events_lost"],
                    etw["discontinuity"],
                    etw["etl_bytes"],
                    flush=True,
                )

        if row["status"] == "ok" or marks or attempt == 3:
            break
        row.update(variant=ver, attempt=attempt, duration=duration)
        with (dest / "startup-errors.jsonl").open("a", encoding="utf8") as log:
            log.write(json.dumps(row, ensure_ascii=False) + "\n")
        print("pre-window failure", row.get("error"), flush=True)
        time.sleep(1)
    row["attempt"] = attempt
    row["etw"] = etw
    row.update(variant=ver, win_samples=list(marks))
    if len(marks) == 2:
        a, btime = marks[0]["host"], marks[1]["host"]
        row["host_cpu"] = round(100 * (1 - (btime[0] - a[0]) / (btime[1] - a[1])), 3)
    with (dest / f"raw-{duration}.jsonl").open("a", encoding="utf8") as f:
        f.write(json.dumps(row, ensure_ascii=False) + "\n")
    if row["status"] != "ok":
        raise RuntimeError(row)
    perf_etw.measure(row, mask, duration)
    return row


def bench(root, dest, options):
    hashes = setup(root, options)
    assert shutil.disk_usage(root).free > 3 * 2**30
    print("workspace", root, flush=True)
    sys.path[:0] = [str(root / "tmp"), str(root / "script")]
    import matrix as m

    bind(os.getpid(), "client")
    os.environ["TOKIO_WORKER_THREADS"] = "2"

    sim_pid = None

    def spawn(role, args):
        nonlocal sim_pid
        proc = m.base.spawn(args)
        try:
            bind(proc.pid, role, startup=role == "sim")
            if role == "sim":
                sim_pid = proc.pid
            if role == "daemon":
                active[:] = [proc.pid, "--script-worker" in args]
            return proc
        except BaseException:
            m.stop_process(proc)
            raise

    active = []

    def wait_pinned(*args):
        status = m.wait_for_capture(metrics, *args)
        # 只在建链期间允许同物理核的第二个线程。预热和两个采样边界均用原掩码。
        assert sim_pid is not None
        bind(sim_pid, "sim")
        stats(sim_pid, "sim")
        if active[1]:
            time.sleep(0.25)
            for i in range(80):
                pid = worker(active[0])
                if len(pid) == 1:
                    try:
                        bind(pid[0], "worker")
                        time.sleep(0.08)
                        if worker(active[0]) == pid and stats(pid[0], "worker"):
                            return status
                    except OSError:
                        pass
                time.sleep(0.025)
            raise RuntimeError("No stable worker")
        return status

    marks = []

    def sample(daemon_pid, sim_pid, expect_worker, recorder_pid=None):
        workers = worker(daemon_pid)
        assert len(workers) == int(expect_worker), ("worker", workers, daemon_pid)
        roles = {"daemon": daemon_pid, "sim": sim_pid, "client": os.getpid()}
        if workers:
            roles["worker"] = workers[0]
        if recorder_pid:
            roles["recorder"] = recorder_pid
        values = {name: stats(pid, name) for name, pid in roles.items()}
        marks.append(dict(qpc=qpc(), processes=values, host=host(), monotonic=time.monotonic()))

        def seconds(name):
            return values.get(name, {}).get("cpu100ns", 0) / 1e7

        return dict(
            daemon=seconds("daemon"),
            sim=seconds("sim"),
            workers=seconds("worker"),
            worker_pids=workers,
            recorder=seconds("recorder"),
        )

    def metrics(cli, url):
        import http.client

        conn = http.client.HTTPConnection(url.split("://")[1], timeout=8)
        try:
            conn.request(
                "POST",
                "/openape.v1.Metrics/GetMetrics",
                bytes(5),
                headers={
                    "content-type": "application/grpc-web+proto",
                    "x-grpc-web": "1",
                    "connection": "close",
                },
            )
            rsp = conn.getresponse()
            buf = rsp.read()
            assert rsp.status == 200 and buf[0] == 0, (rsp.status, buf[:100])
            end = 5 + int.from_bytes(buf[1:5], "big")
            assert buf[end] == 128 and b"grpc-status:0" in buf[end + 5 :].replace(b" ", b""), buf[end:]
            fields = [
                "",
                "daq_fps",
                "daq_frames_total",
                "dropped_frames_total",
                "latency_p50_us",
                "latency_p99_us",
                "latency_samples",
                "queue_depth",
                "rss_bytes",
            ]
            row = dict.fromkeys(fields[1:], 0)
            i = 5
            while i < end:
                key, i = m._varint(buf, i, end)
                if key == 9:
                    value = struct.unpack_from("<d", buf, i)[0]
                    i += 8
                else:
                    assert key % 8 == 0
                    value, i = m._varint(buf, i, end)
                row[fields[key >> 3]] = value
            return row
        finally:
            conn.close()

    runtime = NS(
        bind=bind,
        metrics=metrics,
        spawn=spawn,
        wait_pinned=wait_pinned,
        sample=sample,
        marks=marks,
        measure_tier=m.measure_tier,
    )
    assert not [
        p
        for p in processes()
        if p[0] in {"cargo.exe", "rustc.exe", "openaped.exe", "rec26.exe", "perf_udp.exe"}
    ]
    save(
        dest / "inputs.json",
        dict(
            etw_exe=hashes["switch.exe"],
            etw_helper=sha(here / "perf_fixed/timing.py"),
            paths=hashes,
            affinity_masks=mask,
            sim_startup_mask=startup_mask,
            tokio_threads=2,
            topology=cores,
            tempdir=str(root),
            cli=sys.version,
            driver=sha(Path(__file__)),
            started=m.now_iso(),
        ),
    )
    duration, warmup = options.seconds, 3
    for i in perf_etw.ROUNDS:
        for ver in perf_etw.VERSIONS:
            b = root / ver
            run = root / str(duration) / f"{ver}{i}"
            run.mkdir(parents=True)
            args = NS(
                sim=root / "perf_udp.exe",
                daemon=b / "openaped.exe",
                cli=b / "openape.exe",
                worker=b / "openape-script-worker.exe",
                recorder=root / "rec26.exe",
                script=root / "link-adapter.lua",
                out=run,
                fixed_rate=True,
                lease="",
                duration=duration,
                warmup=warmup,
                settle=0.35,
                tick_us=1000,
            )
            for tier in m.TIERS:
                row = capture_window(root, dest, runtime, args, tier, i, ver)
                print(
                    duration,
                    ver,
                    i,
                    tier,
                    row["resources"]["daemon_cpu_percent"],
                    row["counts"]["daemon_rate_fps"],
                    row["counts"]["daemon_dropped_frames"],
                    flush=True,
                )

            for path in run.glob("*.json"):
                shutil.copyfile(path, dest / f"{duration}-{ver}-{path.name}")
            shutil.rmtree(run)
            for rel, digest in hashes.items():
                assert sha(root / rel) == digest


def main():
    if not __debug__:
        raise RuntimeError("optimized Python disables capture assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("base", "current", "tools", "out"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--seconds", type=int, choices=(10, 30), required=True)
    options = parser.parse_args()
    dest = options.out.resolve()
    dest.mkdir(parents=True)
    try:
        with tempfile.TemporaryDirectory(prefix="openape-p10-") as directory:
            root = Path(directory).resolve()
            assert (
                root.drive.upper() == "C:" and root.parent == Path(os.environ["LOCALAPPDATA"]) / "Temp"
            )
            bench(root, dest, options)
        save(dest / "done.json", dict(clean=not root.exists(), end=time.time()))
        return sp.call([sys.executable, here / "perf_etw.py", dest, "--seconds", str(options.seconds)])
    except BaseException:
        (dest / "error.log").write_text(traceback.format_exc(), encoding="utf8")
        raise


if __name__ == "__main__":
    sys.exit(main())
