"""Build and verify standalone OpenAPE release directories."""

import argparse, hashlib, json, os, shutil, socket, subprocess, sys, tempfile, time, tomllib, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
UI_SOURCE = ROOT / "ui" / "dist"
BINARIES = {
    "windows": ("openape-ui-gpui.exe", "openaped.exe", "openape.exe", "openape-script-worker.exe"),
    "linux": ("openaped", "openape", "openape-script-worker"),
}
FIXTURES = {
    "desktop-demo.asc": ROOT / "fixtures" / "replay" / "desktop-demo.asc",
    "typical.dbc": ROOT / "fixtures" / "dbc" / "typical.dbc",
    "test.elf": ROOT / "fixtures" / "elf" / "test.elf",
    "elf-export-golden.a2l": ROOT / "fixtures" / "a2l" / "elf-export-golden.a2l",
}
SKILLS = {
    "openape-session": ROOT / "crates" / "cli" / "SKILL.md",
    "openape-script": ROOT / "crates" / "script" / "SKILL.md",
}
REQUIRED = (
    {"LICENSE", "VERSION", "COMMIT", "SHA256SUMS"}
    | {f"demo/{name}" for name in FIXTURES}
    | {f"skills/{name}/SKILL.md" for name in SKILLS}
)

def host_platform():
    return "windows" if os.name == "nt" else "linux"

def _runs_here(platform):
    return (platform == "windows" and os.name == "nt") or (platform == "linux" and sys.platform.startswith("linux"))

def _sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()

def _files(root):
    found = set()
    for path in root.rglob("*"):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError(f"禁止非普通项: {path.relative_to(root)}")
        if path.is_file(): found.add(path.relative_to(root).as_posix())
    return found

def _safe_path(root, raw):
    parts, invalid = raw.split("/"), (
        not raw or "\0" in raw or "\\" in raw or raw.startswith("/") or raw[1:2] == ":"
    )
    if invalid or any(part in ("", ".", "..") for part in parts): raise ValueError(f"非法清单路径: {raw!r}")
    try:
        target = root.joinpath(*parts).resolve(strict=True)
    except OSError as error:
        raise ValueError(f"清单文件不存在: {raw}") from error
    if target == root or root not in target.parents or not target.is_file(): raise ValueError(f"清单路径越界: {raw!r}")
    return target

def _manifest(root):
    manifest = root / "SHA256SUMS"
    if not manifest.is_file(): raise ValueError("缺少 SHA256SUMS")
    entries = {}
    for line in manifest.read_text(encoding="utf-8").splitlines():
        digest, separator, raw = line.partition("  ")
        if not separator or len(digest) != 64 or any(char not in "0123456789abcdefABCDEF" for char in digest):
            raise ValueError(f"无效清单行: {line!r}")
        relative = _safe_path(root, raw).relative_to(root).as_posix()
        if relative in entries: raise ValueError(f"清单重复: {raw}")
        entries[relative] = digest.lower()
    return entries

def verify_package(path, platform, smoke=True):
    if platform not in BINARIES: raise ValueError(f"不支持的平台: {platform}")
    source = Path(path)
    if source.is_symlink(): raise ValueError("包目录不能是符号链接")
    root = source.resolve(strict=True)
    if not root.is_dir(): raise ValueError("包路径不是目录")
    actual, entries = _files(root), _manifest(root)
    if set(entries) != actual - {"SHA256SUMS"}: raise ValueError("SHA256SUMS 与实际文件集合不一致")
    for relative, expected in entries.items():
        if _sha256(root.joinpath(*relative.split("/"))) != expected:
            raise ValueError(f"SHA-256 不匹配: {relative}")
    required = REQUIRED | set(BINARIES[platform])
    if platform == "linux":
        required.add("ui/index.html")
    missing = sorted(name for name in required if not (root / name).is_file())
    if missing: raise ValueError(f"包缺少文件: {', '.join(missing)}")
    if any(not (root / name).read_bytes().strip() for name in ("LICENSE", "VERSION", "COMMIT")): raise ValueError("LICENSE、VERSION、COMMIT 不能为空")
    license_text = (root / "LICENSE").read_bytes()
    if b"Permission is hereby granted" not in license_text or b"Apache License" not in license_text: raise ValueError("LICENSE 未完整包含 MIT 与 Apache 许可")
    if platform == "linux" and any(not os.access(root / name, os.X_OK) for name in BINARIES[platform]): raise ValueError("Linux 可执行文件没有执行权限")
    if smoke and _runs_here(platform): run_smoke(root, platform, (root / "VERSION").read_text().strip())
    return root

def run_smoke(package, platform, version, state_dir=None):
    suffix = ".exe" if platform == "windows" else ""
    with tempfile.TemporaryDirectory(prefix="openape-smoke-") as temporary:
        clean = Path(temporary) / "package"
        shutil.copytree(package, clean)
        result = subprocess.run(
            [clean / f"openape{suffix}", "--version"], cwd=clean,
            capture_output=True, text=True, check=True, timeout=15,
        )
        if version not in result.stdout + result.stderr:
            raise ValueError("openape --version 与包内 VERSION 不一致")
        state = Path(state_dir).resolve() if state_dir else Path(temporary) / "state"
        state.mkdir(parents=True, exist_ok=True)
        # 只在隔离副本上模拟卸载。配置和用户数据都在包目录之外。
        config = Path(temporary) / "daemon.toml"
        original = b"schema_version = 1\ntx_id = 0x600\nrx_id = 0x601\n"
        config.write_bytes(original)
        with tempfile.TemporaryDirectory(dir=state) as profile:
            marker = Path(profile) / "user-data"
            marker.write_bytes(b"preserve")
            _check_session(clean, platform, state)
            _check_session(clean, platform, state, config)
            shutil.rmtree(clean)
            if config.read_bytes() != original or marker.read_bytes() != b"preserve":
                raise ValueError("便携包卸载后外部配置或用户数据发生变化")


def _cli(clean, suffix, address, command):
    output = subprocess.check_output(
        [clean / f"openape{suffix}", "--json", f"--via-daemon=http://{address}", command],
        cwd=clean, timeout=10,
    )
    return json.loads(output)


def _check_session(clean, platform, state, config=None):
    replay = config is not None
    suffix = ".exe" if platform == "windows" else ""
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{listener.getsockname()[1]}"
    ui = ["--static-dir", clean / "ui"] if platform == "linux" else []
    mode = [
        "--config", config, "--replay", "demo/desktop-demo.asc", "--dbc", "demo/typical.dbc",
        "--a2l", "demo/elf-export-golden.a2l", "--sample", "0x403c:2",
    ] if replay else ["--demo"]
    process = subprocess.Popen(
        [clean / f"openaped{suffix}", *mode, "--listen", address, "--state-dir", state, *ui],
        cwd=clean, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.monotonic() + 20
        http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise ValueError(f"openaped 提前退出，退出码 {process.returncode}")
            try:
                with http.open(f"http://{address}/healthz", timeout=1) as response:
                    if response.status != 200 or response.read() != b"ok\n":
                        raise ValueError("openaped 健康检查响应错误")
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise TimeoutError("等待 openaped 健康检查超时")
        if platform == "linux":
            with http.open(f"http://{address}/", timeout=2) as page:
                expected = (clean / "ui" / "index.html").read_bytes()
                if page.status != 200 or page.read() != expected:
                    raise ValueError("包内 index.html 响应错误")
        project = _cli(clean, suffix, address, "project")
        ids = {item["id"] for item in project["measurements"]["items"]}
        expected_id = "can:00000100:EngineSpeed" if replay else "xcp:obs_rpm"
        if expected_id not in ids or "xcp:obs_flags" not in ids:
            raise ValueError("工程观测量不完整")
        while time.monotonic() < deadline:
            metrics = _cli(clean, suffix, address, "metrics")
            count = metrics["daq_frames_total"]
            if metrics["dropped_frames_total"] != 0 or (replay and count > 3):
                raise ValueError("演示采集存在丢帧或回放计数越界")
            if count >= 3:
                return
            time.sleep(0.2)
        raise TimeoutError("未收到三条 DAQ 样本")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def _workspace_version():
    return tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]

def _commit():
    return subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()

def _license():
    parts = [b"OpenAPE is licensed under MIT OR Apache-2.0.\n", b"\n=== LICENSE-MIT ===\n", (ROOT / "LICENSE-MIT").read_bytes(),
             b"\n=== LICENSE-APACHE ===\n", (ROOT / "LICENSE-APACHE").read_bytes()]
    return b"\n".join(parts) + b"\n"

def _write_checksums(root):
    (root / "SHA256SUMS").write_text("".join(f"{_sha256(root / name)}  {name}\n" for name in sorted(_files(root) - {"SHA256SUMS"})), encoding="utf-8")

def _check_installation_target(out, report):
    report = Path(report)
    if report.exists() or report.is_symlink(): raise FileExistsError(f"安装报告路径已存在: {report}")
    out, report = out.resolve(strict=False), report.resolve(strict=False)
    if report == out or out in report.parents or report in out.parents:
        raise ValueError("安装报告不得与候选包目录重叠")

def _require_release_bin_dir(bin_dir):
    resolved = bin_dir.resolve(strict=False)
    if bin_dir.is_symlink() or bin_dir.name.lower() != "release" or resolved.name.lower() != "release":
        raise ValueError("安装报告要求 --bin-dir 指向 release 构建目录")

def _verify_package_commit(root, commit):
    actual = (root / "COMMIT").read_text(encoding="utf-8").strip()
    if actual != commit: raise ValueError(f"包内 COMMIT {actual!r} 与当前提交 {commit!r} 不一致")

def _write_installation_report(package, report, platform, version, commit):
    verify_package(package, platform, smoke=False)
    _verify_package_commit(package, commit)
    manifest_sha256 = _sha256(package / "SHA256SUMS")
    payload = {
        "schema_version": 1,
        "kind": "candidate-check",
        "check": "installation",
        "commit": commit,
        "platform": platform,
        "status": "passed",
        "requirement": "M8-03 双平台候选包安装验收",
        "manifest_sha256": manifest_sha256,
        "release_type": "release",
        "installed": True,
        "uninstall_preserved_data": True,
        "evidence": [
            {
                "kind": "local-smoke",
                "platform": platform,
                "version": version,
                "commit": commit,
                "demo": "passed",
                "replay": "passed",
                "isolated_uninstall_preserved_data": True,
            },
            {
                "kind": "package-manifest",
                "file": "SHA256SUMS",
                "sha256": manifest_sha256,
            },
        ],
    }
    report = Path(report)
    report.parent.mkdir(parents=True, exist_ok=True)
    with report.open("x", encoding="utf-8") as output:
        json.dump(payload, output, ensure_ascii=False, indent=2)
        output.write("\n")

def create_package(bin_dir, out, platform, smoke=True, installation_report=None):
    if platform not in BINARIES: raise ValueError(f"不支持的平台: {platform}")
    bin_dir, out = Path(bin_dir), Path(out)
    if out.exists() or out.is_symlink(): raise FileExistsError(f"输出路径已存在: {out}")
    if installation_report is not None:
        _check_installation_target(out, installation_report)
        _require_release_bin_dir(bin_dir)
        if not smoke or not _runs_here(platform):
            raise ValueError("安装报告要求当前平台完成本机 smoke")
    missing = [str(bin_dir / name) for name in BINARIES[platform] if not (bin_dir / name).is_file()]
    if platform == "linux" and not (UI_SOURCE / "index.html").is_file():
        missing.append(str(UI_SOURCE / "index.html"))
    missing.extend(str(path) for path in FIXTURES.values() if not path.is_file())
    missing.extend(str(path) for path in SKILLS.values() if not path.is_file())
    if missing: raise FileNotFoundError(f"缺少构建输入: {', '.join(missing)}")
    version, commit = _workspace_version(), _commit()
    out.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{out.name or 'release'}-", dir=out.parent))
    try:
        for name in BINARIES[platform]:
            shutil.copy2(bin_dir / name, staging / name)
            if platform == "linux":
                (staging / name).chmod(0o755)
        if platform == "linux":
            shutil.copytree(UI_SOURCE, staging / "ui")
        (staging / "demo").mkdir()
        for name, source in FIXTURES.items():
            shutil.copy2(source, staging / "demo" / name)
        (staging / "skills").mkdir()
        for name, source in SKILLS.items():
            target = staging / "skills" / name / "SKILL.md"
            target.parent.mkdir()
            shutil.copy2(source, target)
        (staging / "LICENSE").write_bytes(_license())
        (staging / "VERSION").write_text(version + "\n", encoding="utf-8")
        (staging / "COMMIT").write_text(commit + "\n", encoding="utf-8")
        _write_checksums(staging)
        verify_package(staging, platform, smoke=False)
        smoke_completed = False
        if smoke and _runs_here(platform):
            run_smoke(staging, platform, version)
            smoke_completed = True
        if installation_report is not None:
            if not smoke_completed:
                raise ValueError("安装报告要求当前平台完成本机 smoke")
            _verify_package_commit(staging, commit)
        staging.replace(out)
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise
    if installation_report is not None:
        _write_installation_report(out, installation_report, platform, version, commit)
    return out

def main(argv=None):
    parser = argparse.ArgumentParser(description="打包或校验 OpenAPE 发布目录")
    parser.add_argument("--bin-dir", type=Path, help="已构建二进制目录")
    parser.add_argument("--out", type=Path, help="输出包目录；校验时可用作包路径")
    parser.add_argument("--platform", choices=BINARIES, default=host_platform())
    parser.add_argument("--verify", nargs="?", const="", metavar="DIR", help="校验已有包；省略 DIR 时使用 --out")
    parser.add_argument("--installation-report", type=Path, help="新 release 包本机 smoke 成功后生成的安装报告")
    args = parser.parse_args(argv)
    try:
        if args.verify is not None:
            if args.installation_report is not None:
                raise ValueError("--installation-report 只能随新建候选包生成，不能复用已有包")
            target = Path(args.verify) if args.verify else args.out
            if target is None:
                parser.error("--verify 需要包目录，或同时给 --out")
            verify_package(target, args.platform)
        else:
            if args.bin_dir is None or args.out is None:
                parser.error("打包需要 --bin-dir 和 --out")
            create_package(
                args.bin_dir,
                args.out,
                args.platform,
                installation_report=args.installation_report,
            )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"错误: {error}\n")

if __name__ == "__main__":
    main()
