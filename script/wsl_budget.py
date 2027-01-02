"""WSL 空间守卫。只使用现有挂载，命令放在 -- 后。"""

import argparse
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys

GIB = 1024**3
INTERVAL = 5
ROOT = Path("/")
SYSTEM = Path("/mnt/c")
DIRECTORIES = {
    "target": ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"),
    "tmp": ("TMPDIR", "TMP", "TEMP"),
}


def mounts():
    result = {}
    with open("/proc/self/mountinfo", encoding="utf-8", errors="surrogateescape") as lines:
        for line in lines:
            left, right = line.rstrip().split(" - ", 1)
            fields = left.split()
            path = Path(re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), fields[4]))
            result[path] = (fields[0], fields[3], *right.split(maxsplit=2))
    return result


def mount_device(path):
    if path.resolve(strict=True) != path or not path.is_dir() or not path.is_mount():
        raise RuntimeError(f"{path} 必须是真实挂载点，路径不得含符号链接或 ..")
    return path.stat().st_dev


def check(args):
    host = Path("/mnt") / args.host_drive.lower()
    build = args.build_root
    limits = {host: args.host_gib, ROOT: 40}
    limits[SYSTEM] = max(limits.get(SYSTEM, 0), args.system_gib)
    if build in limits:
        raise RuntimeError(f"{build} 必须为独立卷")
    limits[build] = 6
    table = mounts()
    devices = set()
    ids = []
    for path, minimum in limits.items():
        if path not in table:
            raise RuntimeError(f"{path} 不是挂载点")
        devices.add(mount_device(path))
        mount_id, root, fs, source, options = table[path]
        ids.append(mount_id)
        if path in (host, SYSTEM):
            drive = path.name.upper() + ":"
            drvfs = fs == "drvfs" or (fs == "9p" and "aname=drvfs" in options)
            if not drvfs or root != "/" or source.upper() not in (drive, drive + r"\134", drive + "\\"):
                raise RuntimeError(f"{path} 未挂载 Windows {drive} 根目录")
        usage = shutil.disk_usage(path)
        if path == build and (usage.total > 56 * GIB or root != "/"):
            raise RuntimeError(f"{build} 必须为不超过 56 GiB 的完整卷")
        if usage.free <= minimum * GIB:
            raise RuntimeError(f"{path} 可用 {usage.free / GIB:.3f} GiB，须大于 {minimum} GiB")
    if len(devices) != len(limits) or any(build in p.parents for p in table):
        raise RuntimeError(f"{build} 必须为独立卷且不能有嵌套挂载")
    if not os.access(build, os.W_OK | os.X_OK):
        raise RuntimeError(f"{build} 不可写入")
    for name in DIRECTORIES:
        path = build / name
        writable = path.is_dir() and os.access(path, os.W_OK | os.X_OK)
        if path.is_symlink() or (path.exists() and not writable):
            raise RuntimeError(f"{path} 必须为可写的普通目录")
    return ids


def run(args):
    ids = check(args)
    if args.check:
        print("挂载与空间检查通过")
        return 0

    env = os.environ.copy()
    for name, keys in DIRECTORIES.items():
        path = args.build_root / name
        path.mkdir(exist_ok=True)
        env.update(dict.fromkeys(keys, str(path)))
    for key in ("CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG"):
        env.setdefault(key, "0")

    def verify():
        if check(args) != ids:
            raise RuntimeError("挂载已更换")

    verify()
    job = subprocess.Popen(args.command, env=env, start_new_session=True)
    try:
        while True:
            try:
                code = job.wait(timeout=INTERVAL)
                return code if code >= 0 else 128 - code
            except subprocess.TimeoutExpired:
                verify()
    except BaseException:
        # 在回收组长前终止整个新会话的初始进程组，避免 PID 复用。
        if job.returncode is None:
            try:
                os.killpg(job.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            job.wait()
        raise


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--host-drive", required=True, type=str.upper, choices=["C", "D"])
    parser.add_argument("--host-gib", type=int, default=80, help="WSL 所在盘保留量，默认 80 GiB")
    parser.add_argument("--system-gib", type=int, default=24, help="C 盘保留量，默认 24 GiB")
    parser.add_argument("--build-root", required=True, type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.command[:1] == ["--"]:
        args.command.pop(0)
    if args.check == bool(args.command):
        parser.error("请选择 --check 或提供 -- 命令")
    if min(args.host_gib, args.system_gib) <= 0:
        parser.error("保留量必须为正整数")
    args.build_root = args.build_root.absolute()
    try:
        return run(args)
    except (OSError, RuntimeError, ValueError) as exc:
        print(f"空间保护停止作业：{exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    def interrupted(signum, frame):
        raise SystemExit(128 + signum)

    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, interrupted)
    sys.exit(main())
