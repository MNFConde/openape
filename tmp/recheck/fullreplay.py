#!/usr/bin/env python3
"""Run sibling replay.py with bounded subprocess lifetime and test memory.

Usage: python .mutation/fullreplay.py DATA.json EXISTING_OUTPUT_DIR

The process must already be in the correct source checkout and the output
directory must already exist. DATA keeps replay.py's existing schema. Its
baseline layout locks the exact test and ignored roster; no extra source or
ignored-list fields are needed. Only replay.sp.run is wrapped.
"""
from __future__ import annotations

import gzip
import json
import os
import platform
import re
import resource
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

RUNNER_ENV = "OPENAPE_FULLREPLAY_TEST_RUNNER"
DEFAULT_MEMORY_MIB = 4096
DEFAULT_BUILD_TIMEOUT = 1800.0
DEFAULT_KILL_GRACE = 15.0
COMPILE_MARKER = re.compile(
    r"(?:^|\n)(?:error(?:\[[A-Z0-9]+\])?:|could not compile|failed to compile)", re.I
)


def digest(blob: bytes) -> str:
    import hashlib
    return hashlib.sha256(blob).hexdigest()


def target_runner_mode() -> None:
    if os.environ.get(RUNNER_ENV) != "1":
        return
    if len(sys.argv) < 2:
        raise SystemExit("fullreplay target runner: missing test executable")
    limit = int(os.environ.get("OPENAPE_FULLREPLAY_MEMORY_MIB", str(DEFAULT_MEMORY_MIB))) * 1024 * 1024
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
    os.execv(sys.argv[1], sys.argv[1:])


def host_target() -> str:
    configured = os.environ.get("CARGO_BUILD_TARGET")
    if configured:
        return configured
    arch = platform.machine().lower()
    triples = {
        "x86_64": "x86_64-unknown-linux-gnu",
        "amd64": "x86_64-unknown-linux-gnu",
        "aarch64": "aarch64-unknown-linux-gnu",
        "arm64": "aarch64-unknown-linux-gnu",
        "riscv64": "riscv64gc-unknown-linux-gnu",
    }
    try:
        return triples[arch]
    except KeyError as exc:
        raise ValueError(f"unsupported Linux host architecture for Cargo runner: {arch}") from exc


def target_runner_env_name(target: str) -> str:
    return "CARGO_TARGET_" + target.upper().replace("-", "_").replace(".", "_") + "_RUNNER"


def cargo_test_command(argv: list[str]) -> tuple[list[str], float, float] | None:
    if not argv or Path(argv[0]).name != "timeout":
        return None
    if len(argv) < 5 or argv[1] != "-k":
        raise ValueError(f"unrecognized timeout command from replay.py: {argv!r}")
    grace = float(argv[2].removesuffix("s"))
    timeout = float(argv[3].removesuffix("s"))
    command = argv[4:]
    if len(command) < 2 or Path(command[0]).name != "cargo" or command[1] != "test":
        return None
    return command, timeout, grace


class RunWrapper:
    def __init__(self, out: Path, target: str, memory_mib: int,
                 build_timeout: float, kill_grace: float):
        self.out = out
        self.runner_env = target_runner_env_name(target)
        self.memory_mib = memory_mib
        self.build_timeout = build_timeout
        self.kill_grace = kill_grace
        self.events: list[dict[str, Any]] = []
        self.original_run = subprocess.run

    def run(self, command, **kwargs):
        argv = [os.fspath(x) for x in command]
        test_call = cargo_test_command(argv)
        timeout = self.build_timeout
        grace = self.kill_grace
        if test_call is not None:
            argv, timeout, grace = test_call

        env = dict(kwargs.pop("env", None) or os.environ)
        if test_call is not None:
            env[self.runner_env] = "python3 -B " + str(Path(__file__).resolve())
            env[RUNNER_ENV] = "1"
            env["OPENAPE_FULLREPLAY_MEMORY_MIB"] = str(self.memory_mib)
        kwargs.pop("stdout", None)
        kwargs.pop("stderr", None)
        check = bool(kwargs.pop("check", False))
        cwd = kwargs.pop("cwd", None)
        stdin = kwargs.pop("stdin", None)
        if kwargs:
            raise ValueError(f"unexpected subprocess.run options from replay.py: {sorted(kwargs)}")

        started = time.monotonic()
        proc = subprocess.Popen(
            argv, cwd=cwd, env=env, stdin=stdin,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        timed_out = False
        try:
            output, _ = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                output, _ = proc.communicate(timeout=grace)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                output, _ = proc.communicate()
        code = 124 if timed_out else int(proc.returncode)
        text = output.decode(errors="replace")
        compile_lines = []
        lines = text.splitlines()
        for index, line in enumerate(lines):
            if re.search(r"error(?:\[[A-Z0-9]+\])?:|could not compile|failed to compile", line, re.I):
                compile_lines.extend(lines[max(0, index - 2):min(len(lines), index + 5)])
        event = {
            "command": argv,
            "kind": "test" if test_call is not None else "build-or-other",
            "returncode": code,
            "timed_out": timed_out,
            "seconds": time.monotonic() - started,
            "output_sha256": digest(output),
            "compile_error_excerpt": compile_lines[:160],
        }
        self.events.append(event)
        if compile_lines:
            index = len(self.events)
            with (self.out / "compile-evidence.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(event, ensure_ascii=False, sort_keys=True) + "\n")
            (self.out / f"compile-evidence-{index:04d}.log.gz").write_bytes(gzip.compress(output))
        if check and code != 0:
            raise subprocess.CalledProcessError(code, argv, output=output)
        return subprocess.CompletedProcess(argv, code, stdout=output)


def main() -> int:
    target_runner_mode()
    if sys.platform != "linux":
        raise ValueError("fullreplay process-group and RLIMIT_AS handling requires Linux/WSL")
    if len(sys.argv) not in (3, 4):
        raise SystemExit("usage: fullreplay.py DATA.json EXISTING_OUTPUT_DIR [MEMORY_MIB]")
    data_path = Path(sys.argv[1]).resolve()
    out = Path(sys.argv[2]).resolve()
    memory_mib = int(sys.argv[3]) if len(sys.argv) == 4 else DEFAULT_MEMORY_MIB
    if not out.is_dir():
        raise ValueError(f"replay output directory must already exist: {out}")
    if memory_mib < 256:
        raise ValueError("test-process memory limit must be at least 256 MiB")

    data = json.loads(data_path.read_bytes())
    for field in ("package", "base", "ids", "hash"):
        if field not in data:
            raise ValueError(f"replay input is missing {field!r}")
    base = data["base"]
    if (not isinstance(base.get("layout"), dict) or not base["layout"]
            or not isinstance(base.get("tests"), list) or len(base["tests"]) != 3):
        raise ValueError("replay baseline must provide layout and three test counts")
    if not isinstance(data["ids"], list) or len(data["ids"]) != len(set(data["ids"])):
        raise ValueError("replay IDs must be a unique JSON list")

    sibling = Path(__file__).resolve().with_name("replay.py")
    spec = __import__("importlib.util", fromlist=["spec_from_file_location"]).spec_from_file_location(
        "openape_fullreplay_core", sibling
    )
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load sibling replay module: {sibling}")
    replay = __import__("importlib.util", fromlist=["module_from_spec"]).module_from_spec(spec)
    spec.loader.exec_module(replay)

    # replay.run performs the authoritative control/layout comparison and its
    # own repeated-kill classification. Only its subprocess boundary is wrapped.
    wrapper = RunWrapper(out, host_target(), memory_mib,
                         DEFAULT_BUILD_TIMEOUT, DEFAULT_KILL_GRACE)
    replay.sp.run = wrapper.run
    try:
        replay.run(data, out)
    finally:
        (out / "fullreplay-processes.json").write_text(
            json.dumps({
                "package": data["package"],
                "memory_mib_per_test_process": memory_mib,
                "process_events": wrapper.events,
                "published": False,
            }, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
    return 0


if __name__ == "__main__":
    target_runner_mode()
    raise SystemExit(main())
