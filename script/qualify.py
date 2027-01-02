"""M8 同提交测试程序准备、采集长测、隔离桌面与准入清单。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import candidate_gate
import diagnostics
import stability

RECONNECT = "one_hundred_demo_reconnects_close_the_previous_stream"
SUFFIX = ".exe" if os.name == "nt" else ""


def write(path, payload):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(payload, stream, ensure_ascii=False, indent=2)
        stream.write("\n")


def proof(root, path):
    with path.open("rb") as stream:
        return {"report": path.relative_to(root).as_posix(),
                "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def prepare(root, release):
    command = ["cargo", "test", "--no-run", "--locked", "--message-format=json",
               "-p", "openape-daemon", "--test", "runtime_e2e", "--test", "demo"]
    names = ["runtime_e2e", "demo"]
    if release:
        command.extend(["--release", "-p", "openape-desktop-source", "-p", "openape-session", "-p", "openape-script", "-p", "openape-xcp"])
        for target in diagnostics.TARGETS:
            if target not in names:
                names.append(target)
                command.extend(["--test", target])
    result = subprocess.check_output(command, text=True, encoding="utf-8")
    targets = {}
    for line in result.splitlines():
        entry = json.loads(line)
        if entry.get("reason") == "compiler-artifact" and entry.get("executable"):
            targets[entry["target"]["name"]] = Path(entry["executable"])
    windows = targets["openaped"].suffix == ".exe"
    platform = "windows" if windows else "linux"
    binaries = root / ("tests-" + platform)
    binaries.mkdir()
    for name in [*names, "openaped"]:
        shutil.copy2(targets[name], binaries / (name + (".exe" if windows else "")))
    return binaries, platform


def run_soak(root, binaries, commit, seconds):
    platform = stability.current_platform()
    package = root / platform
    if seconds >= 28800:
        if (package / "COMMIT").read_text().strip() != commit:
            raise ValueError("长测候选包提交不匹配")
        candidate_gate.package_release.verify_package(package, platform, smoke=False)
    daemon_root = package if seconds >= 28800 else binaries
    os.environ["OPENAPE_TEST_DAEMON"] = str((daemon_root / ("openaped" + SUFFIX)).resolve())
    raw = stability.run_soak(
        binaries / ("runtime_e2e" + SUFFIX), seconds=seconds,
        interval=30 if seconds >= 28800 else 2, timeout=seconds + 600,
        commit=commit, max_rss_growth_bytes=128 * stability.MIB, max_handle_growth=8,
    )
    if seconds >= 28800:
        raw["manifest_sha256"] = proof(package, package / "SHA256SUMS")["sha256"]
    recording = root / f"recording-{platform}.json"
    write(recording, raw)
    if raw["status"] != "passed":
        raise RuntimeError(str(raw["errors"]))
    result = subprocess.run([binaries / ("demo" + SUFFIX), RECONNECT, "--exact", "--nocapture"],
                            capture_output=True, timeout=180, check=True)
    if b"1 passed; 0 failed" not in result.stdout or RECONNECT.encode() not in result.stdout:
        raise RuntimeError("重连用例没有执行")
    reconnect = root / f"reconnect-{platform}.json"
    write(reconnect, dict(kind="reconnect", commit=commit, platform=platform,
                          status="passed", reconnects=100, test=RECONNECT,
                          output=result.stdout.decode("utf-8", errors="replace")))
    report = {k: raw[k] for k in ("duration_seconds", "dropped", "resource_passed", "reopened")}
    write(root / f"long-test-{platform}.json", dict(
        schema_version=1, kind="candidate-check", check="long-test", commit=commit,
        requirement="M8-01", platform=platform, status="passed", reconnects=100,
        evidence=[proof(root, recording), proof(root, reconnect)], **report))


def desktop(root, package, commit):
    if (package / "COMMIT").read_text().strip() != commit:
        raise ValueError("桌面包提交不匹配")
    output = root / "desktop"
    output.mkdir()
    subprocess.run(["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                    "-File", "script/desktop-smoke.ps1", "-BinDir", package,
                    "-OutputDirectory", output, "-VerifyWorkspace", "-VerifyEditor"], check=True)
    files = []
    for suffix in (".workspace-empty.png", ".workspace-mixed.png", ".workspace-offline.png",
                   ".workspace-live.png", ".editor-result.png"):
        (path,) = output.glob("*" + suffix)
        files.append(path)
    (log,) = (p for p in output.glob("*.log") if "Result=PASS" in p.read_text(encoding="utf-8", errors="replace"))
    files.append(log)
    write(root / "desktop.json", dict(
        schema_version=1, kind="candidate-check", check="desktop", platform="windows",
        commit=commit, status="passed", requirement="M7-02",
        manifest_sha256=proof(package, package / "SHA256SUMS")["sha256"],
        evidence=[proof(root, path) for path in files]))


def manifest(commit):
    platforms = ("linux", "windows")
    return dict(schema_version=1, kind="candidate-manifest", commit=commit,
                regression_reports=["regression-Linux", "regression-Windows"],
                golden_report="golden.json",
                checks={"desktop": "desktop.json", **{
                    name: [f"{name}-{p}.json" for p in platforms]
                    for name in ("installation", "long-test")}},
                packages={p: p for p in platforms},
                known_limitations=["ZLG 需要显式通道", "外部配置验证限 schema v1",
                                   "F6 仅保存单路观测窗口"],
                m10_checklist=["M10-HW 双设备现场试点", "M10-01 真机通信与格式", "M10-02 台架标定与恢复",
                               "M10-03 使用体验", "M10-04 交付确认"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "diagnostics", "soak", "desktop", "gate"])
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--seconds", type=int, default=28800)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--local-dual", action="store_true", help="本机双端实测替代专用作业，仍须提供其余 CI 和全部实测报告")
    args = parser.parse_args()
    root = args.root.resolve()
    root.mkdir(parents=True, exist_ok=True)
    platform = stability.current_platform()
    binaries = root / ("tests-" + platform)
    if args.action == "prepare":
        actual = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        if actual != args.commit:
            raise ValueError("测试程序与当前检出提交不匹配")
        binaries, platform = prepare(root, args.release)
        write(binaries / "build.json", dict(commit=args.commit, platform=platform))
    elif args.action == "diagnostics":
        candidate_gate.package_release.verify_package(root / platform, platform, smoke=False)
        diagnostics.run(root, platform, args.commit)
    elif args.action == "soak":
        if json.loads((binaries / "build.json").read_text()) != dict(commit=args.commit, platform=platform):
            raise ValueError("测试程序来自其他提交或平台")
        run_soak(root, binaries, args.commit, args.seconds)
    elif args.action == "desktop":
        desktop(root, root / "windows", args.commit)
    else:
        data = manifest(args.commit)
        if args.local_dual:
            data["execution"] = "local-dual"
        results = json.loads(os.environ.get("RESULTS", "{}"))
        data["jobs"] = {key: value.get("result") for key, value in results.items()}
        write(root / "manifest.json", data)
        report, code = candidate_gate.evaluate(data, base_dir=root, expected_commit=args.commit)
        write(root / "summary.json", report)
        print(json.dumps(report["failures"], ensure_ascii=False))
        return code
    return 0


if __name__ == "__main__":
    sys.exit(main())
