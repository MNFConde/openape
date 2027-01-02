"""冻结软件诊断清单，执行并复核逐项证据。

预期用例、夹具摘要与独立期望由同目录 diagnostics_manifest.json 冻结；
本模块只读取、校验和执行清单，不从通过结果反推预期。
"""
import contextlib
import copy
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
MANIFEST_PATH = Path(__file__).resolve().with_name("diagnostics_manifest.json")
SCHEMA_VERSION = 1
SCOPE = "M9-software"
EXCLUDED_SCOPES = ("M10-HW",)
PLATFORMS = ("linux", "windows")
LAYERS = ("design", "compile", "integration", "package")
SIMULATIONS = ("software", "virtual-bus", "udp-sim-ecu", "native-fake",
               "udp-probe", "replay")
GUIDE = "session-guide"
GUIDE_TEST = "guide_and_reacquire"
GUIDE_SOURCE = "crates/cli/SKILL.md"
GUIDE_PACKAGE_PATH = "skills/openape-session/SKILL.md"
HEX64 = re.compile(r"^[0-9a-f]{64}$")
STEP_PATTERN = re.compile(r"^(?:M5-30|M9(?:-\d{2})?)(?:\.\d{2})?$")
TARGET_PATTERN = re.compile(r"^[a-z][a-z0-9_-]*$")
TEST_PATTERN = re.compile(r"^[a-z][a-z0-9_]*$")
TOP_KEYS = {
    "schema_version", "scope", "excluded_scopes", "platforms", "layers",
    "simulations", "package_paths", "case_count", "platform_case_counts",
    "cases",
}
CASE_KEYS = {
    "scope", "step", "target", "test", "platforms", "layer", "simulation",
    "fixtures", "fixture_sha256", "injection", "expectation",
    "forbidden_side_effects", "cleanup",
}
CASE_OPTIONAL = {"recovery"}
FIXTURE_KEYS = {"path", "format", "sha256"}
EXPECTATION_KEYS = {"verdict", "outcome"}
TEST_SCOPE = "test-process"
GUIDE_SCOPE = "package-guide"
CASE_TIMEOUT_SECONDS = 180
GUIDE_TIMEOUT_SECONDS = 600
ELAPSED_GRACE_SECONDS = 1
CLEANUP_RECEIPT_KEYS = {
    "scope", "isolated_tmpdir", "entries_removed", "removed", "absent",
    "process_exited", "exit_code", "case_id", "attachment_sha256",
    "process_scope", "observed_descendants", "device_locks_reacquired", "listeners_closed", "sampled_tcp_listeners",
}
TEST_RESULT_PATTERN = re.compile(
    r"test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; "
    r"(\d+) filtered out(?:; finished in (\d+(?:\.\d+)?)s)?"
)


def executable(platform, name):
    return name + (".exe" if platform == "windows" else "")


def require(condition, message="诊断证据与预期不符"):
    if not condition:
        raise ValueError(message)


def digest(path):
    path = Path(path)
    require(path.is_file() and not path.is_symlink())
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _relative_parts(raw, label):
    require(isinstance(raw, str) and raw, f"{label}路径为空")
    require("\0" not in raw and ":" not in raw and "\\" not in raw
            and not raw.startswith("/"), f"非法{label}路径: {raw!r}")
    parts = raw.split("/")
    require(all(part not in ("", ".", "..") for part in parts), f"非法{label}路径: {raw!r}")
    return parts


def _safe_file(root, raw, label):
    parts = _relative_parts(raw, label)
    root = Path(root).resolve()
    current = root
    for part in parts:
        current = current / part
        require(not current.is_symlink(), f"{label}不能使用符号链接: {raw}")
    try:
        resolved = current.resolve(strict=True)
    except OSError as error:
        raise ValueError(f"{label}不存在: {raw}") from error
    require(root in resolved.parents and resolved.is_file(),
            f"{label}不是普通文件或越界: {raw}")
    return current


def fixture_file_digest(path, fmt):
    require(fmt in ("text", "binary"), "夹具格式无效")
    with Path(path).open("rb") as stream:
        data = stream.read()
    if fmt == "text":
        try:
            data.decode("utf-8")
        except UnicodeDecodeError as error:
            raise ValueError(f"文本夹具不是 UTF-8: {path}") from error
        data = data.replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def fixture_set_digest(entries):
    lines = "".join(
        f"{entry['path']}\t{entry['format']}\t{entry['sha256']}\n"
        for entry in sorted(entries, key=lambda item: item["path"])
    )
    return hashlib.sha256(lines.encode("utf-8")).hexdigest()


def _check_keys(value, required, optional=(), label="对象"):
    require(isinstance(value, dict), f"{label}不是对象")
    keys = set(value)
    missing = set(required) - keys
    require(not missing, f"{label}缺少字段: {', '.join(sorted(missing))}")
    extra = keys - set(required) - set(optional)
    require(not extra, f"{label}包含多余字段: {', '.join(sorted(extra))}")


def _check_string_list(value, label):
    require(isinstance(value, list) and value, f"{label}不能为空")
    require(all(isinstance(item, str) and item.strip() for item in value),
            f"{label}必须是非空字符串列表")
    require(len(value) == len(set(value)), f"{label}不能重复")


def _check_string_sequence(value, label):
    require(isinstance(value, list) and value, f"{label}不能为空")
    require(all(isinstance(item, str) and item.strip() for item in value),
            f"{label}必须是非空字符串列表")


def _check_exact_set(value, expected, label):
    _check_string_list(value, label)
    require(set(value) == set(expected), f"{label}必须包含: {', '.join(expected)}")


def _validate_guide_summary(summary, ops_count, label):
    require(isinstance(summary, dict), f"{label}.summary 必须是对象")
    _check_keys(summary, {"request_ids", "revisions", "probe", "restored", "reacquired", "demo_restored", "udp_fault", "backlog"},
                label=f"{label}.summary")
    require(_same_json(summary["udp_fault"], dict(blackhole_attempts=2, recovery_attempts=2,
            epochs=[0, 0, 1], disconnected=True, config_restored=True, udp_rebound=True)),
            f"{label}.summary.udp_fault 非法")
    require(_same_json(summary["backlog"], dict(reason="slow_consumer", accounted=True, resumed=True)),
            f"{label}.summary.backlog 非法")
    request_ids = summary["request_ids"]
    require(isinstance(request_ids, list) and len(request_ids) == ops_count
            and all(type(item) is int for item in request_ids)
            and request_ids == list(range(1, ops_count + 1)),
            f"{label}.summary.request_ids 非法")
    revisions = summary["revisions"]
    require(isinstance(revisions, list) and len(revisions) == 3
            and all(type(item) is int for item in revisions),
            f"{label}.summary.revisions 非法")
    require(isinstance(summary["probe"], str) and summary["probe"].strip(),
            f"{label}.summary.probe 非法")
    require(type(summary["restored"]) is bool and summary["restored"] is True,
            f"{label}.summary.restored 必须为 true")
    require(summary["demo_restored"] is True, f"{label}.summary.demo_restored 必须为 true")
    require(type(summary["reacquired"]) is bool and summary["reacquired"] is True,
            f"{label}.summary.reacquired 必须为 true")


def _reject_constant(value):
    raise ValueError(f"预期清单包含非有限数值: {value}")


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"预期清单包含重复键: {key}")
        result[key] = value
    return result


def _strict_json_loads(payload, label):
    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, f"{label}包含重复键: {key}")
            result[key] = value
        return result

    def reject_constant(value):
        raise ValueError(f"{label}包含非有限数值: {value}")

    try:
        return json.loads(payload, object_pairs_hook=unique_object,
                          parse_constant=reject_constant)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"{label}不是合法 UTF-8 JSON") from error


def _same_json(left, right):
    def encoded(value):
        return json.dumps(
            value, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
            allow_nan=False,
        )

    try:
        return encoded(left) == encoded(right)
    except (TypeError, ValueError) as error:
        raise ValueError("诊断证据包含非法的 JSON 数值或类型") from error


def validate_manifest(document, root=ROOT):
    root = Path(root)
    _check_keys(document, TOP_KEYS, label="预期清单")
    require(type(document["schema_version"]) is int
            and document["schema_version"] == SCHEMA_VERSION,
            "预期清单 schema_version 不符")
    require(document["scope"] == SCOPE, "预期清单 scope 必须为 M9 软件范围")
    _check_string_list(document["excluded_scopes"], "excluded_scopes")
    require(set(document["excluded_scopes"]) == set(EXCLUDED_SCOPES),
            "M10-HW 必须单列排除")
    require(document["platforms"] == list(PLATFORMS), "预期清单平台集合不符")
    _check_exact_set(document["layers"], LAYERS, "layers")
    _check_exact_set(document["simulations"], SIMULATIONS, "simulations")

    package_paths = document["package_paths"]
    require(isinstance(package_paths, dict) and package_paths, "package_paths 不能为空")
    destinations = set()
    for source, destination in package_paths.items():
        _relative_parts(source, "夹具来源")
        _relative_parts(destination, "包内夹具")
        require(destination not in destinations, "包内夹具路径重复")
        destinations.add(destination)
    require(package_paths.get(GUIDE_SOURCE) == GUIDE_PACKAGE_PATH, "随包指南路径映射不符")

    case_count = document["case_count"]
    require(type(case_count) is int and case_count > 0, "预期清单 case_count 非法")
    platform_counts = document["platform_case_counts"]
    require(isinstance(platform_counts, dict) and set(platform_counts) == set(PLATFORMS),
            "platform_case_counts 必须覆盖全部冻结平台")
    for platform in PLATFORMS:
        count = platform_counts[platform]
        require(type(count) is int and count > 0,
                f"platform_case_counts.{platform} 非法")

    cases = document["cases"]
    require(isinstance(cases, list) and cases, "预期清单 cases 不能为空")
    require(len(cases) == case_count, "预期用例数量不符")
    seen = set()
    used = set()
    fixture_formats = {}
    fixture_digests = {}  # 仅在本次清单校验内复用同路径、同格式的实测摘要。
    observed_counts = {platform: 0 for platform in PLATFORMS}
    for index, case in enumerate(cases):
        label = f"cases[{index}]"
        _check_keys(case, CASE_KEYS, CASE_OPTIONAL, label)
        require(case["scope"] == SCOPE, f"{label}.scope 必须为 M9-software")
        require(isinstance(case["step"], str) and STEP_PATTERN.fullmatch(case["step"]),
                f"{label}.step 非法或不属于 M9: {case['step']!r}")
        require(isinstance(case["target"], str) and TARGET_PATTERN.fullmatch(case["target"]),
                f"{label}.target 非法")
        require(isinstance(case["test"], str) and TEST_PATTERN.fullmatch(case["test"]),
                f"{label}.test 非法")
        key = (case["step"], case["target"], case["test"])
        require(key not in seen, f"预期用例重复: {'/'.join(key)}")
        seen.add(key)
        platforms = case["platforms"]
        require(isinstance(platforms, list) and platforms, f"{label}.platforms 不能为空")
        require(len(platforms) == len(set(platforms))
                and all(item in PLATFORMS for item in platforms),
                f"{label}.platforms 非法")
        require(platforms == [item for item in PLATFORMS if item in platforms],
                f"{label}.platforms 顺序与冻结平台不符")
        for platform in platforms:
            observed_counts[platform] += 1
        require(case["layer"] in LAYERS, f"{label}.layer 非法")
        require(case["simulation"] in SIMULATIONS, f"{label}.simulation 非法")

        fixtures = case["fixtures"]
        require(isinstance(fixtures, list) and fixtures, f"{label}.fixtures 不能为空")
        paths = set()
        for fixture_index, entry in enumerate(fixtures):
            fixture_label = f"{label}.fixtures[{fixture_index}]"
            _check_keys(entry, FIXTURE_KEYS, label=fixture_label)
            require(entry["format"] in ("text", "binary"), f"{fixture_label}.format 非法")
            require(isinstance(entry["sha256"], str) and HEX64.fullmatch(entry["sha256"]),
                    f"{fixture_label}.sha256 非法")
            _relative_parts(entry["path"], fixture_label)
            require(entry["path"] not in paths, f"{fixture_label}.path 重复: {entry['path']}")
            paths.add(entry["path"])
            previous_format = fixture_formats.get(entry["path"])
            require(previous_format is None or previous_format == entry["format"],
                    f"夹具格式冲突: {entry['path']}")
            fixture_formats[entry["path"]] = entry["format"]
            if previous_format is None:
                path = _safe_file(root, entry["path"], fixture_label)
                fixture_digests[entry["path"]] = fixture_file_digest(path, entry["format"])
            require(fixture_digests[entry["path"]] == entry["sha256"],
                    f"夹具摘要不匹配: {entry['path']}")
        used.update(paths)
        require(isinstance(case["fixture_sha256"], str)
                and HEX64.fullmatch(case["fixture_sha256"])
                and case["fixture_sha256"] == fixture_set_digest(fixtures),
                f"{label}.fixture_sha256 不匹配")
        require(isinstance(case["injection"], str) and case["injection"].strip(),
                f"{label}.injection 不能为空")

        expectation = case["expectation"]
        require(isinstance(expectation, dict), f"{label}.expectation 必须是对象")
        if case["target"] == GUIDE:
            _check_keys(expectation, EXPECTATION_KEYS | {"ops", "summary"},
                        label=f"{label}.expectation")
            _check_string_sequence(expectation["ops"], f"{label}.expectation.ops")
            _validate_guide_summary(expectation["summary"], len(expectation["ops"]), label)
        else:
            _check_keys(expectation, EXPECTATION_KEYS, label=f"{label}.expectation")
        require(expectation["verdict"] == "passed", f"{label}.expectation.verdict 必须为 passed")
        require(isinstance(expectation["outcome"], str) and expectation["outcome"].strip(),
                f"{label}.expectation.outcome 不能为空")
        _check_string_list(case["forbidden_side_effects"], f"{label}.forbidden_side_effects")
        _check_string_list(case["cleanup"], f"{label}.cleanup")
        if "recovery" in case:
            require(isinstance(case["recovery"], dict) and case["recovery"],
                    f"{label}.recovery 必须是非空对象")

    require(observed_counts == platform_counts, "平台用例数量与冻结清单不符")
    guides = [case for case in cases if case["target"] == GUIDE]
    require(len(guides) == 1, "随包指南用例缺失或重复")
    guide = guides[0]
    require(guide["step"] == "M9-04" and guide["test"] == GUIDE_TEST,
            "随包指南唯一键不符")
    require(guide["layer"] == "package" and guide["simulation"] == "software",
            "随包指南执行层或模拟链路不符")
    require(GUIDE_SOURCE in {entry["path"] for entry in guide["fixtures"]},
            "随包指南用例缺少指南源文件")
    require(set(package_paths) <= used, "包内夹具映射引用了未冻结的夹具")
    return document


def load_manifest(path=None, root=None):
    manifest_path = Path(MANIFEST_PATH if path is None else path)
    root_path = Path(ROOT if root is None else root)
    require(not manifest_path.is_symlink(), "预期清单不能是符号链接")
    require(manifest_path.is_file(), "缺少诊断预期清单")
    try:
        document = json.loads(manifest_path.read_text(encoding="utf-8"),
                              object_pairs_hook=_unique_object,
                              parse_constant=_reject_constant)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError("诊断预期清单不是合法 UTF-8 JSON") from error
    return validate_manifest(document, root_path)


_MANIFEST = load_manifest()
CASES = tuple(
    (case["step"], case["target"], case["test"])
    for case in _MANIFEST["cases"] if case["target"] != GUIDE
)
RECOVERY = {
    case["test"]: copy.deepcopy(case["recovery"])
    for case in _MANIFEST["cases"] if "recovery" in case
}
TARGETS = sorted({target for _, target, _ in CASES})
_GUIDE_CASE = next(case for case in _MANIFEST["cases"] if case["target"] == GUIDE)
GUIDE_OPS = tuple(_GUIDE_CASE["expectation"]["ops"])
SUMMARY = copy.deepcopy(_GUIDE_CASE["expectation"]["summary"])


def plan(root, platform, commit, package_hash):
    tests = root / ("tests-" + platform)
    build = tests / "build.json"
    require(tests.is_dir() and not tests.is_symlink(), "测试夹具目录无效")
    require(build.is_file() and not build.is_symlink(), "缺少测试构建清单")
    require(json.loads(build.read_bytes()) == dict(commit=commit, platform=platform),
            "测试夹具与提交或平台不匹配")
    manifest = load_manifest()
    require(platform in manifest["platforms"], "诊断平台不在冻结清单中")
    inputs = {t: digest(tests / executable(platform, t)) for t in TARGETS}
    inputs[GUIDE] = package_hash
    cases = [case for case in manifest["cases"] if platform in case["platforms"]]
    require(cases, "诊断平台没有预期用例")
    require(len(cases) == manifest["platform_case_counts"][platform],
            "诊断平台用例数量与冻结清单不符")
    identifiers = [
        f"{case['step']}/{case['target']}/{case['test']}/{platform}"
        for case in cases
    ]
    attachments = [f"{case['target']}-{case['test']}.log" for case in cases]
    require(len(identifiers) == len(set(identifiers)), "诊断用例重复")
    require(len(attachments) == len(set(attachments)), "诊断附件重复")
    require(GUIDE not in TARGETS, "随包指南与测试夹具重名")
    rows = []
    for case in cases:
        target = case["target"]
        row = dict(
            schema_version=SCHEMA_VERSION,
            case_id=f"{case['step']}/{target}/{case['test']}/{platform}",
            scope=case["scope"],
            step=case["step"],
            commit=commit,
            platform=platform,
            target=target,
            expected=case["test"],
            layer=case["layer"],
            simulation=case["simulation"],
            fixtures=copy.deepcopy(case["fixtures"]),
            fixture_sha256=case["fixture_sha256"],
            injection=case["injection"],
            expectation=copy.deepcopy(case["expectation"]),
            forbidden_side_effects=list(case["forbidden_side_effects"]),
            cleanup=list(case["cleanup"]),
            input_sha256=inputs[target],
            manifest_sha256=package_hash,
            attachment=f"{target}-{case['test']}.log",
        )
        if "recovery" in case:
            row["recovery"] = copy.deepcopy(case["recovery"])
        rows.append(row)
    return rows


def verify_package_fixtures(package, cases):
    require(isinstance(cases, list) and cases
            and all(isinstance(row, dict) for row in cases),
            "诊断用例列表无效")
    raw_package = Path(package)
    require(raw_package.is_dir() and not raw_package.is_symlink(), "候选包目录无效")
    package_root = raw_package.resolve()
    manifest = load_manifest()
    used = {
        entry["path"]
        for row in cases
        for entry in row.get("fixtures", [])
        if isinstance(entry, dict) and isinstance(entry.get("path"), str)
    }
    require(used, "诊断用例缺少夹具摘要")
    if any(row.get("target") == GUIDE for row in cases):
        require(GUIDE_SOURCE in used, "随包指南用例缺少夹具摘要")
    known = {
        entry["path"]: (entry["sha256"], entry["format"])
        for case in manifest["cases"]
        for entry in case["fixtures"]
    }
    for source, relative in manifest["package_paths"].items():
        if source not in used:
            continue
        require(source in known, f"夹具 {source} 未冻结摘要")
        expected, fmt = known[source]
        path = _safe_file(package_root, relative, "候选包夹具")
        require(fixture_file_digest(path, fmt) == expected,
                f"候选包夹具摘要与冻结清单不符: {relative}")


def redact(rows):
    require(isinstance(rows, list) and len(rows) == 9 and all(isinstance(r, dict) for r in rows))
    require([r.get("request_id") for r in rows] == SUMMARY["request_ids"])
    require([r.get("status") for r in rows] == ["ok"] * 3 + ["error"] + ["ok"] * 5)
    require(rows[3].get("code") == SUMMARY["probe"] and rows[8].get("result") == "exit")
    results = [r.get("result") for r in rows]
    require(all(isinstance(results[i], dict) for i in range(8)))
    require(all(results[i].get("committed") is True for i in (4, 6)))
    require(results[3].get("ok") is False)
    require([results[i].get("config_revision") for i in (1, 5, 7)] == SUMMARY["revisions"])
    original, changed, restored = (results[i].get("digest") for i in (1, 5, 7))
    require(original and changed and original != changed and original == restored)
    require(results[2].get("digest") == original and results[2].get("valid") is True)
    require(all(isinstance(results[i].get("config"), dict) for i in (4, 6)))
    require(results[4].get("digest") == changed and results[4]["config"].get("digest") == changed)
    require(results[6].get("digest") == original and results[6]["config"].get("digest") == original)
    require(results[4]["config"].get("config_revision") == SUMMARY["revisions"][1])
    require(results[6]["config"].get("config_revision") == SUMMARY["revisions"][2])
    return {k: v for k, v in SUMMARY.items() if k not in ("reacquired", "demo_restored", "udp_fault", "backlog")}


def guide_commands(text):
    commands = [line for line in text.splitlines() if line.startswith("{")]
    require(len(commands) == len(GUIDE_OPS), "随包指南请求数量不符")
    for request_id, (line, op) in enumerate(zip(commands, GUIDE_OPS), 1):
        try:
            item = json.loads(line)
        except json.JSONDecodeError as error:
            raise ValueError("随包指南请求不是合法 JSON") from error
        require(isinstance(item, dict) and type(item.get("request_id")) is int
                and item["request_id"] == request_id, "随包指南请求编号不符")
        require(item.get("op") == op, "随包指南操作顺序不符")
    return commands


def discover_guide(package, platform, address):
    cli = package / executable(platform, "openape")
    require(cli.is_file() and not cli.is_symlink(), "随包 CLI 缺失")
    env = dict(os.environ, COLUMNS="200")

    def run(*arguments):
        result = subprocess.run(
            [cli, *arguments], encoding="utf8", capture_output=True,
            timeout=30, check=False, env=env,
        )
        require(result.returncode == 0, "随包 CLI 指引不可用")
        return result.stdout

    top = run("--help")
    require(re.search(r"\bsession\s+--guide\b", top), "顶层帮助未提示 session --guide")
    session_help = run("session", "--help")
    require("--guide" in session_help, "session 帮助未列出 --guide")
    skill = package.joinpath(*GUIDE_PACKAGE_PATH.split("/"))
    require(skill.is_file() and not skill.is_symlink(), "随包指南文件缺失")
    expected = skill.read_text(encoding="utf8")
    output = run(f"--via-daemon=http://{address}", "session", "--guide")
    require(output == expected, "CLI 指南与随包指南不一致")
    return guide_commands(output)


def _guide_wait_ready(proc, address, label):
    for _ in range(200):
        require(proc.poll() is None, f"{label}提前退出")
        try:
            with socket.create_connection(address, timeout=.2):
                return
        except OSError:
            time.sleep(.05)
    raise ValueError(f"{label}未启动")


def _count_entries(path):
    path = Path(path)
    if path.is_dir() and not path.is_symlink():
        return sum(1 for _ in path.rglob("*"))
    return 0 if not path.exists() and not path.is_symlink() else 1


def _remove_isolated_dir(path, label):
    path = Path(path)
    residue = _count_entries(path)
    try:
        if path.is_symlink():
            path.unlink()
        elif path.exists():
            shutil.rmtree(path)
    except OSError as error:
        raise ValueError(f"{label}清理失败: {error}") from error
    require(not path.exists() and not path.is_symlink(),
            f"{label}清理后仍有残留: {path.name}")
    return residue


@contextlib.contextmanager
def _isolated_scratch(prefix, directory=None):
    path = Path(tempfile.mkdtemp(prefix=prefix, dir=directory))
    result = {"entries_removed": 0}
    try:
        yield str(path), result
    finally:
        result["entries_removed"] = _remove_isolated_dir(path, "隔离临时目录")


def _stop_process(proc, label):
    if proc.poll() is None:
        proc.terminate()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired as error:
        proc.kill()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired as kill_error:
            raise ValueError(f"{label}无法终止") from kill_error
        raise ValueError(f"{label}未在超时内退出，已强制终止") from error
    require(proc.poll() is not None, f"{label}仍在运行")


def _check_device_locks(scratch):
    """只复核当前用例隔离目录中仍在的设备锁，拒绝跟随链接。"""
    directory = Path(scratch) / "openape-locks"
    require(not directory.is_symlink() and not getattr(directory, "is_junction", lambda: False)(),
            "设备锁目录不能是链接")
    if not directory.exists():
        return 0
    require(directory.is_dir(), "设备锁路径不是目录")
    count = 0
    for path in directory.glob("*.lock"):
        require(not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1,
                "设备锁不是独立普通文件")
        try:
            with path.open("r+b") as stream:
                if os.name == "nt":
                    import msvcrt
                    msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
                    msvcrt.locking(stream.fileno(), msvcrt.LK_UNLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(stream, fcntl.LOCK_UN)
        except OSError as error:
            raise ValueError("无法重新取得设备锁") from error
        count += 1
    return count


def _check_listener_closed(address):
    # 主动连接能区分已关闭的监听器和 TCP TIME_WAIT，不向端口发送业务请求。
    import errno
    # WSL 回环转发可能短暂保留旧监听，必须实测拒绝，超时不算成功。
    deadline = time.monotonic() + 5
    while True:
        with socket.socket() as probe:
            probe.settimeout(3)
            code = probe.connect_ex(address)
        if code in (errno.ECONNREFUSED, getattr(errno, "WSAECONNREFUSED", 10061)):
            return 1
        require(code == 0 and time.monotonic() < deadline, "诊断监听端口未确认关闭")
        time.sleep(.1)


def _scratch_env(path):
    return dict(os.environ, TMPDIR=str(path), TMP=str(path), TEMP=str(path))


def _run_test(binary, row, output, env):
    from diagnostic_process import run_guarded
    display = ["--show-output"] if "recovery" in row else []
    result, tree = run_guarded(
        [str(binary.resolve()), "--exact", row["expected"], "--color", "never", *display],
        cwd=ROOT, env=env, timeout=CASE_TIMEOUT_SECONDS)
    output.write(result.stdout.encode("utf8"))
    require(tree["timed_out"] is False, f"诊断用例超时: {row['expected']}")
    require(tree["guard_passed"] is True and tree["observation_complete"] is True
            and tree["process_tree_exited"] is True
            and tree["cleanup_attempted"] is False and not tree["errors"]
            and tree["remaining_pids"] == [], "用例进程树未正常退出或观测不完整")
    require(result.returncode == 0 and tree["returncode"] == 0,
            f"诊断用例失败: {row['expected']} 退出码 {result.returncode}")
    if tree["platform"] == "windows":
        # Job 包含等待放行的包装器和实际测试程序，两者都不是测试的后代。
        total = tree["job_total_processes"]
        require(type(total) is int and total >= 2 and tree["job_active_processes"] == 0,
                "Windows 诊断 Job 进程计数不符")
        descendants = total - 2
    else:
        descendants = len(tree["observed_descendant_pids"])
    ports = tree["sampled_tcp_listeners"]
    _validate_ports(row, ports)
    for port in ports:
        _check_listener_closed(("127.0.0.1", port))
    return descendants, ports


def _validate_ports(case, ports):
    require(isinstance(ports, list) and all(type(p) is int and 1 <= p <= 65535 for p in ports)
            and ports == sorted(set(ports)), "监听端口观测无效")
    if case["target"] == "runtime_e2e":
        require(ports, "原包服务未观测到监听端口")


def resource_record(receipt):
    return "OPENAPE_RESOURCES " + json.dumps({
        key: receipt[key] for key in
        ("sampled_tcp_listeners", "listeners_closed", "device_locks_reacquired")
    }, sort_keys=True)


def cleanup_receipt(scope, entries_removed, *, descendants, locks, listeners, ports=None):
    require(scope in (TEST_SCOPE, GUIDE_SCOPE), "清理回执范围无效")
    require(type(entries_removed) is int and entries_removed >= 0, "清理条目计数无效")
    return {
        "scope": scope,
        "isolated_tmpdir": True,
        "entries_removed": entries_removed,
        "removed": True,
        "absent": True,
        "process_exited": True,
        "process_scope": "isolated-tree" if scope == TEST_SCOPE else "guide-children",
        "observed_descendants": descendants,
        "device_locks_reacquired": locks,
        "listeners_closed": listeners,
        "sampled_tcp_listeners": ports,
        "exit_code": 0 if scope == TEST_SCOPE else None,
    }


def validate_cleanup_receipt(case, receipt, expected_hash):
    scope = GUIDE_SCOPE if case["target"] == GUIDE else TEST_SCOPE
    _check_keys(receipt, CLEANUP_RECEIPT_KEYS, label="清理回执")
    require(receipt["case_id"] == case["case_id"] and receipt["attachment_sha256"] == expected_hash,
            "清理回执与用例或附件不匹配")
    require(receipt["scope"] == scope, "清理回执范围不符")
    require(receipt["isolated_tmpdir"] is True, "清理回执缺少隔离临时目录")
    require(type(receipt["entries_removed"]) is int and receipt["entries_removed"] >= 0,
            "清理回执条目计数无效")
    require(receipt["removed"] is True and receipt["absent"] is True,
            "清理回执未确认临时目录已移除")
    require(receipt["process_exited"] is True, "清理回执未确认进程退出")
    for field in ("device_locks_reacquired", "listeners_closed"):
        require(type(receipt[field]) is int and receipt[field] >= 0, f"清理回执 {field} 无效")
    descendants = receipt["observed_descendants"]
    if scope == TEST_SCOPE:
        ports = receipt["sampled_tcp_listeners"]
        _validate_ports(case, ports)
        require(receipt["process_scope"] == "isolated-tree" and type(descendants) is int
                and descendants >= 0 and receipt["listeners_closed"] == len(ports), "测试进程观测不符")
        require(type(receipt["exit_code"]) is int and receipt["exit_code"] == 0,
                "清理回执退出码不符")
    else:
        require(receipt["process_scope"] == "guide-children" and descendants is None
                and receipt["sampled_tcp_listeners"] is None and receipt["listeners_closed"] == 3
                and receipt["device_locks_reacquired"] >= 1, "指南监听或进程观测不符")
        # 指南由多个进程组成，daemon 由执行器显式终止，不虚构统一退出码。
        require(receipt["exit_code"] is None, "指南清理回执不应有统一退出码")
    return receipt


def _udp_fault_drill(session, state):
    """隔离回环黑洞耗尽一次重试，再单独建链，首包丢弃后允许第二次成功。"""
    import concurrent.futures
    import threading

    def call(operations):
        rows = session([json.dumps(dict(op, request_id=i))
                        for i, op in enumerate(operations, 1)])
        require(len(rows) == len(operations)
                and _same_json([row.get("request_id") for row in rows],
                               list(range(1, len(rows) + 1)))
                and rows[-1].get("result") == "exit", "UDP 故障演练回执缺失或错序")
        return rows

    def receive():
        packet, peer = ecu.recvfrom(2048)
        require(peer[0] == "127.0.0.1", "UDP 故障演练收到非回环请求")
        return packet, peer

    def check_empty():
        try:
            receive()
        except TimeoutError:
            return
        raise ValueError("UDP 故障演练存在额外命令")

    def respond():
        # 独立手写 XCP CONNECT/DISCONNECT 字节，不复用客户端编码或解码。
        packets = []
        while not stop.is_set():
            try:
                packet, peer = receive()
            except TimeoutError:
                continue
            packets.append(packet)
            if len(packets) <= 2:
                require(packet == b"\xff\x00", "UDP 恢复阶段出现非 CONNECT 命令")
                if len(packets) == 2:
                    active = peer
                    ecu.sendto(bytes.fromhex("ff 05 00 08 08 00 01 01"), peer)
            else:
                require(len(packets) == 3 and packet == b"\xfe" and peer == active,
                        "UDP 恢复阶段出现额外命令或错误的 DISCONNECT")
                ecu.sendto(b"\xff", peer)
                return packets
        raise ValueError("UDP 恢复阶段未收到完整命令序列")

    with socket.socket(type=socket.SOCK_DGRAM) as ecu:
        ecu.bind(("127.0.0.1", 0))
        address = ecu.getsockname()
        ecu.settimeout(.1)
        config = (f'schema_version = 2\nxcp_udp = "127.0.0.1:{address[1]}"\n'
                  '[adapter]\nreconnect_attempts = 1\nreconnect_delay_ms = 20\n')
        first = call([dict(op="effective"), dict(op="apply", toml=config, revision=2,
                      operation_id="diag-udp"), dict(op="capabilities"), dict(op="connect"),
                      dict(op="capabilities"), dict(op="exit")])
        require([row.get("status") for row in first] == ["ok"] * 3 + ["error", "ok", "ok"]
                and first[1]["result"]["committed"] is True
                and first[3].get("code") == "FailedPrecondition"
                and "超时" in first[3].get("message", ""), "UDP 黑洞未返回预期超时")
        lost = [receive()[0] for _ in range(2)]
        require(lost == [b"\xff\x00"] * 2, "UDP 黑洞阶段命令不符")
        check_empty()
        stop = threading.Event()
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(respond)
            try:
                second = call([dict(op="connect"), dict(op="capabilities"), dict(op="disconnect"),
                               dict(op="rollback", revision=3, operation_id="diag-udp-restore"),
                               dict(op="effective"), dict(op="exit")])
            finally:
                stop.set()
            packets = pending.result()
        check_empty()
        require(all(row.get("status") == "ok" for row in second)
                and second[0]["result"]["linked"] is True and second[0]["result"]["channel"] == "udp"
                and second[2]["result"]["linked"] is False
                and second[2]["result"]["capturing"] is False
                and second[3]["result"]["committed"] is True
                and second[4]["result"]["config_revision"] == 4
                and second[4]["result"]["digest"] == first[0]["result"]["digest"],
                "UDP 断开或配置恢复不符")
        require(not (Path(state) / "write-audit.jsonl").exists()
                and not any((Path(state) / "snapshots").glob("*")), "故障演练产生了写入副作用")
    with socket.socket(type=socket.SOCK_DGRAM) as probe:
        probe.bind(address)
    evidence = dict(blackhole_attempts=len(lost), recovery_attempts=len(packets) - 1,
                    epochs=[row["result"]["connection_epoch"]
                            for row in (first[2], first[4], second[1])],
                    disconnected=True, config_restored=True, udp_rebound=True)
    require(_same_json(evidence, SUMMARY["udp_fault"]), "UDP 故障演练连接代次或重试数不符")
    return evidence


def _lock_fault_drill(daemon, session):
    """只在隔离目录内争用 SocketCAN 锁，通道名超过 Linux 接口名上限。"""
    channel = "openape-diag-no-device"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = sock.getsockname()
    addr = f"127.0.0.1:{address[1]}"

    def probe():
        rows = session([json.dumps(dict(request_id=1, op="probe",
                        toml=f'schema_version = 2\nchannel = "{channel}"\n')),
                        '{"request_id":2,"op":"exit"}'], addr)
        require(len(rows) == 2 and rows[0].get("request_id") == 1
                and rows[0].get("status") == "error" and rows[0].get("code") == "probe_unavailable"
                and rows[0]["result"]["ok"] is False and rows[0]["result"]["channel"] == channel
                and rows[1] == dict(request_id=2, status="ok", result="exit"),
                "隔离设备探测未按预期拒绝")
        return rows[0]["result"]["message"]

    holder_code = """
import os, pathlib, sys, time
with open(sys.argv[1], 'r+b') as stream:
    if os.name == 'nt':
        import msvcrt
        msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
    pathlib.Path(sys.argv[2]).touch()
    time.sleep(60)
"""
    with _isolated_scratch("openape-diag-lock-") as (state, cleanup):
        env = _scratch_env(state)
        proc = subprocess.Popen([daemon, "--backend", "socketcan", "--listen", addr,
                                 "--state-dir", state], env=env,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            _guide_wait_ready(proc, address, "设备锁演练服务")
            baseline = probe()
            require("已被占用" not in baseline and _check_device_locks(state) == 1,
                    "探测未产生可重新取得的设备锁")
            lock = next((Path(state) / "openape-locks").glob("*.lock"))
            ready = Path(state) / "holder.ready"
            holder = subprocess.Popen([sys.executable, "-I", "-c", holder_code, lock, ready],
                                      env=env, stdin=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 10
                while not ready.exists():
                    require(holder.poll() is None and time.monotonic() < deadline, "独立持锁进程未就绪")
                    time.sleep(.02)
                require(f"{channel} 已被占用" in probe() and holder.poll() is None,
                        "原包探测未识别跨进程设备锁冲突")
            finally:
                holder.kill()
                holder.wait(timeout=10)
            require(probe() == baseline, "持锁进程强退后设备探测未恢复")
        finally:
            _stop_process(proc, "设备锁演练服务")
        closed = _check_listener_closed(address)
        locks = _check_device_locks(state)
        require(locks == 1, "强退后未重新取得设备锁")
    return cleanup["entries_removed"], closed, locks


def _proto_fields(data):
    """只解析 AdapterEvent 和 GapSample 需要的 varint 与长度前缀字段。"""
    pos = 0

    def number():
        nonlocal pos
        value = 0
        for shift in range(0, 64, 7):
            require(pos < len(data), "订阅字段截断")
            byte = data[pos]
            pos += 1
            value |= (byte & 127) << shift
            if byte < 128:
                require(value < 2**64, "订阅字段溢出")
                return value
        raise ValueError("订阅字段过长")

    fields = {}
    while pos < len(data):
        key = number()
        tag, wire = divmod(key, 8)
        require(tag and tag not in fields and wire in (0, 2), "订阅字段重复或类型异常")
        value = number()
        if wire == 2:
            end = pos + value
            require(end <= len(data), "订阅载荷截断")
            value = data[pos:end]
            pos = end
        fields[tag] = value
    return fields


def _delivery(data):
    fields = _proto_fields(data)
    require(fields.get(1) == 1 and type(fields.get(12)) is int
            and fields[12] > 0 and not ({16, 18} & fields.keys())
            and (17 in fields) != (19 in fields), "订阅事件版本、序号或载荷异常")
    if 17 in fields:
        require(isinstance(fields[17], bytes) and fields[17], "DTO 载荷为空")
        return [fields[12], "dto", 0]
    require(isinstance(fields[19], bytes), "空洞类型异常")
    gap = _proto_fields(fields[19])
    require(gap.get(1) == b"slow_consumer" and type(gap.get(2)) is int
            and gap[2] > 0, "非慢端空洞或缺失丢弃数")
    return [fields[12], "slow_consumer", gap[2]]


def _check_backlog(trace):
    require(isinstance(trace, list) and 4 <= len(trace) <= 256, "订阅记录数量异常")
    require(_same_json(trace[0], [1, "dto", 0]), "缺少积压前的首条 DTO")
    cursor = 1
    skipped = resumed = 0
    for item in trace:
        require(isinstance(item, list) and len(item) == 3, "订阅记录结构异常")
        seq, kind, count = item
        require(type(seq) is int and seq == cursor < 2**64 and type(count) is int,
                "订阅序号与空洞不连续")
        if kind == "dto":
            require(count == 0, "DTO 不得计为丢弃")
            cursor += 1
            if skipped:
                resumed += 1
        else:
            require(kind == "slow_consumer" and 0 < count < 2**64, "慢端空洞计数异常")
            skipped += count
            cursor += count
            resumed = 0
    require(skipped and resumed >= 2, "未观测到积压空洞或未连续恢复")
    return dict(reason="slow_consumer", accounted=True, resumed=True)


def _backlog_drill(address):
    """回环 h2c 单流。只给一个字节窗口，收到 DATA 后暂停，再放行并核对缺口。"""
    def frame(kind, flags, stream, body):
        return (len(body).to_bytes(3, "big") + bytes([kind, flags])
                + stream.to_bytes(4, "big") + body)

    def read(size):
        buf = bytearray()
        while len(buf) < size:
            remaining = deadline - time.monotonic()
            require(remaining > 0, "订阅演练超时")
            sock.settimeout(remaining)
            part = sock.recv(size - len(buf))
            require(part, "订阅提前关闭")
            buf.extend(part)
        return bytes(buf)

    # HPACK 静态表 POST、http，其他字段用无索引字面量，不依赖第三方 gRPC 包。
    def literal(index, value):
        return bytes([index, len(value)]) + value

    headers = (b"\x83\x86" + literal(4, b"/openape.v1.Adapter/SubscribeVersioned")
               + literal(1, f"127.0.0.1:{address[1]}".encode())
               + b"\x0f\x10\x10application/grpc\x00\x02te\x08trailers")
    request = b"\x08\x01\x12\x0adto_stream"
    deadline = time.monotonic() + 10
    with socket.create_connection(address, timeout=3) as sock:
        sock.sendall(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
                     + frame(4, 0, 0, b"\x00\x04\x00\x00\x00\x01")
                     + frame(1, 4, 1, headers)
                     + frame(0, 1, 1, len(request).to_bytes(5, "big") + request))
        buf = bytearray()
        trace = []
        resumed = None
        released = False
        while len(trace) < 256:
            header = read(9)
            size = int.from_bytes(header[:3], "big")
            require(size <= 16384, "订阅帧过长")
            kind, flags = header[3:5]
            body = read(size)
            if kind in (4, 6) and not flags & 1:
                sock.sendall(frame(kind, 1, 0, body if kind == 6 else b""))
            require(kind not in (3, 7) and not (kind in (0, 1) and flags & 1),
                    "订阅被拒绝或提前结束")
            if kind != 0:
                continue
            require(header[5:] == b"\x00\x00\x00\x01" and flags == 0, "订阅数据帧异常")
            buf.extend(body)
            if not released:
                require(len(buf) == 1, "慢端窗口未生效")
                time.sleep(1)
                sock.sendall(frame(8, 0, 1, (65534).to_bytes(4, "big")))
                released = True
            while len(buf) >= 5:
                end = 5 + int.from_bytes(buf[1:5], "big")
                require(buf[0] == 0 and 5 < end <= 8192, "订阅消息压缩或长度异常")
                if len(buf) < end:
                    break
                item = _delivery(bytes(buf[5:end]))
                del buf[:end]
                trace.append(item)
                if item[1] == "slow_consumer":
                    resumed = 0
                elif resumed is not None:
                    resumed += 1
                    if resumed == 2:
                        _check_backlog(trace)
                        return trace
        raise ValueError("未触发慢端空洞")


def guide(package, platform, daemon):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = sock.getsockname()
    addr = f"127.0.0.1:{address[1]}"
    cli = package / executable(platform, "openape")
    commands = discover_guide(package, platform, addr)

    def session(lines, endpoint=addr):
        command = [cli, "--via-daemon=http://" + endpoint, "session"]
        result = subprocess.run(command, input="\n".join(lines) + "\n", encoding="utf8",
                                capture_output=True, timeout=30, check=True)
        return [_strict_json_loads(line, "原包会话") for line in result.stdout.splitlines()]

    with _isolated_scratch("openape-diag-guide-") as (state, cleanup):
        proc = subprocess.Popen([daemon, "--listen", addr, "--state-dir", state],
                                env=_scratch_env(state), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            _guide_wait_ready(proc, address, "诊断服务")

            report = redact(session(commands))
            again = session([commands[0], commands[-1]])
            require(len(again) == 2 and all(r["status"] == "ok" for r in again))
            require(again[0]["result"]["config_revision"] == 2 and again[1]["result"] == "exit")
            report["udp_fault"] = _udp_fault_drill(session, state)
        finally:
            _stop_process(proc, "诊断服务")
        closed = _check_listener_closed(address)
        locks = _check_device_locks(state)
    lock_entries, lock_closed, lock_count = _lock_fault_drill(daemon, session)
    drill_entries, drill_closed, drill_locks, trace = guide_write_drill(package, platform, daemon)
    report.update(backlog=_check_backlog(trace), deliveries=trace)
    payload = json.dumps(dict(report, reacquired=True, demo_restored=True), sort_keys=True).encode()
    return payload, cleanup_receipt(GUIDE_SCOPE, cleanup["entries_removed"] + drill_entries + lock_entries,
                                    descendants=None, locks=locks + drill_locks + lock_count,
                                    listeners=closed + drill_closed + lock_closed)


def guide_write_drill(package, platform, daemon):
    ch, sym, reported = "demo", "cal_kp", "0x00002090"
    initial, written = "00 00 c0 3f", "00 00 20 40"
    package = package.resolve()
    exe = package / executable(platform, "openape")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    addr = f"127.0.0.1:{port}"

    def run(*args, expected=0):
        result = subprocess.run([exe, "--json", f"--via-daemon=http://{addr}", *args],
                                cwd=str(package), capture_output=True, timeout=30,
                                encoding="utf8", errors="replace", check=False)
        require(result.returncode == expected, f"指南演练退出码不符: {args[0]}")
        return result

    def rows(state, name):
        path = Path(state) / name
        return [json.loads(x) for x in path.read_text(encoding="utf8").splitlines()
                if x.strip()] if path.is_file() else []

    def read(value):
        data = json.loads(run("read", "--channel", ch, "--address", "0x2090", "--len", "4").stdout)
        require((data.get("channel"), data.get("address"), data.get("len"), data.get("data_hex"))
                == (ch, reported, 4, value), "指南演练读回不符")

    def write(value, before, after):
        data = json.loads(run("write", "--channel", ch, "--elf", "demo/test.elf",
                              "--a2l", "demo/elf-export-golden.a2l", "--symbol", sym,
                              "--value", str(value), "--actor", "bench").stdout)
        require(data.get("channel") == ch and data.get("range_checked") is False,
                "指南演练通道或量程标志不符")
        require((data.get("symbol"), data.get("address"), data.get("before_hex"),
                 data.get("after_hex")) == (sym, reported, before, after)
                and data.get("audited_at") and data.get("snapshot_path"),
                "指南演练写入响应不符")
        return data

    with _isolated_scratch("openape-guide-drill-") as (state, cleanup):
        proc = subprocess.Popen([daemon, "--demo", "--listen", addr, "--state-dir", state],
                                env=dict(_scratch_env(state), OPENAPE_SUBSCRIPTION_SLOT_ITEMS="8"),
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        session = None
        try:
            _guide_wait_ready(proc, ("127.0.0.1", port), "指南演练 daemon ")
            trace = _backlog_drill(("127.0.0.1", port))
            read(initial)
            err = Path(state) / "session.err"
            with err.open("wb") as stderr:
                session = subprocess.Popen(
                    [exe, f"--via-daemon=http://{addr}", "session", "--actor", "bench"],
                    cwd=str(package), stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                    stderr=stderr, text=True, encoding="utf8", errors="replace")
            deadline = time.monotonic() + 10
            while "已获得独占交互权" not in err.read_text(encoding="utf8", errors="replace"):
                require(session.poll() is None and time.monotonic() < deadline,
                        "指南演练 session 未获得交互权")
                time.sleep(.05)
            acquired = [r for r in rows(state, "interaction.jsonl") if r.get("action") == "acquire"]
            require(len(acquired) == 1 and re.fullmatch(r"cli:bench@[0-9a-f]{32}",
                    str(acquired[0].get("actor", ""))), "交互取得审计不符")
            holder = acquired[0]["actor"]
            rejected = run("write", "--channel", ch, "--elf", "demo/test.elf", "--a2l",
                           "demo/elf-export-golden.a2l", "--symbol", sym, "--value", "2.5",
                           "--actor", "bench", expected=40)
            fault = json.loads(rejected.stderr)
            message = str(fault.get("message", ""))
            require(not rejected.stdout.strip() and fault.get("code") == 4004
                    and fault.get("severity") == "error" and holder in message
                    and all(x in message for x in ("正在独占操作", "等待释放", "人工接管")),
                    "交互拒绝诊断不符")
            snaps = Path(state) / "snapshots"
            require(not (snaps.is_dir() and any(snaps.iterdir())) and not rows(state, "write-audit.jsonl"),
                    "拒绝写入产生快照或审计")
            session.communicate('{"request_id":1,"op":"exit"}\n', timeout=20)
            require(session.returncode == 0, "session 退出码不符")
            events = rows(state, "interaction.jsonl")
            require(any(r.get("action") == "denied" and str(r.get("method", "")).endswith("WriteLease/Acquire")
                        for r in events)
                    and any(r.get("action") == "release" and r.get("actor") == holder for r in events),
                    "交互审计不符")
            first = write("2.5", initial, written)
            read(written)
            second = write("1.5", written, initial)
            read(initial)

            files = {p.resolve() for p in snaps.iterdir()} if snaps.is_dir() else set()
            audit = rows(state, "write-audit.jsonl")
            require(len(files) == 2 and len(audit) == 2, "快照或审计条数不符")
            paths = [Path(item["snapshot_path"]).resolve() for item in (first, second)]
            require(set(paths) == files and all(p.parent == snaps.resolve() for p in paths),
                    "快照路径不符")

            def compact(value):
                return str(value).replace(" ", "").lower()

            for index, (before, after) in enumerate(((initial, written), (written, initial))):
                snap = json.loads(paths[index].read_text(encoding="utf8"))
                entries = snap.get("entries")
                require(snap.get("schema_version") == 1 and snap.get("mode") == "with_a2l"
                        and isinstance(entries, list) and len(entries) == 1, "快照结构不符")
                entry, row = entries[0], audit[index]
                require(entry.get("symbol") == sym and entry.get("address") == reported
                        and entry.get("raw") == compact(before), "快照缺少正确的写前值")
                require(row.get("symbol") == sym and row.get("address") == reported
                        and row.get("mode") == "with_a2l"
                        and re.fullmatch(r"cli:bench@[0-9a-f]{32}", str(row.get("actor", ""))),
                        "写入审计对象或主体不符")
                require(compact(row.get("before")) == compact(before)
                        and compact(row.get("after")) == compact(after), "写入审计值不符")
                for stamp in (snap.get("taken_at_unix_ms"), row.get("at_unix_ms")):
                    require(type(stamp) is int and stamp > 0, "快照或审计时间无效")
        finally:
            try:
                if session is not None:
                    _stop_process(session, "指南演练 session")
            finally:
                _stop_process(proc, "指南演练 daemon")
        closed = _check_listener_closed(("127.0.0.1", port))
        locks = _check_device_locks(state)
    return cleanup["entries_removed"], closed, locks, trace


def recovery_evidence(case, log):
    entries = [line for line in log.splitlines() if line.startswith("OPENAPE_RECOVERY")]
    expected = case.get("recovery", RECOVERY.get(case["expected"]))
    if expected is None:
        require(not entries, "非恢复用例包含恢复证据")
        return {}
    require(len(entries) == 1 and entries[0].startswith("OPENAPE_RECOVERY "), "恢复证据条数不符")
    measured = _strict_json_loads(entries[0][len("OPENAPE_RECOVERY "):], "恢复实测记录")
    require(json.dumps(measured, sort_keys=True) == json.dumps(expected, sort_keys=True))
    return {"observed": measured}


def test_log_observation(case, log):
    expected = case["expected"]
    lines = log.splitlines()
    require(lines.count("running 1 test") == 1, "缺少或重复测试运行头")
    require(re.findall(r"^test (.+) \.\.\. .*?$", log, re.M) == [expected], "测试名与预期不符")
    require(lines.count(f"test {expected} ... ok") == 1, "测试通过行缺失或重复")
    results = [line for line in lines if line.startswith("test result: ")]
    require(len(results) == 1, "测试结果行缺失或重复")
    match = TEST_RESULT_PATTERN.fullmatch(results[0])
    require(match is not None, "测试存在跳过、失败或数量不符")
    require(
        lines.index("running 1 test") < lines.index(f"test {expected} ... ok")
        < lines.index(results[0]),
        "测试输出顺序异常",
    )
    finished = float(match.group(2)) if match.group(2) is not None else None
    if finished is not None:
        require(math.isfinite(finished) and 0 <= finished <= CASE_TIMEOUT_SECONDS,
                "测试耗时非有限或超过超时限制")
    return {
        "scope": TEST_SCOPE,
        "test": expected,
        "status": "ok",
        "running": 1,
        "passed": 1,
        "failed": 0,
        "ignored": 0,
        "measured": 0,
        "filtered_out": int(match.group(1)),
        "finished_s": finished,
    }


def test_log_ok(case, log):
    test_log_observation(case, log)


def observed_evidence(case, log):
    if case["target"] == GUIDE:
        summary = case["expectation"]["summary"]
        measured = _strict_json_loads(log, "随包指南输出")
        require(isinstance(measured, dict), "随包指南输出必须是对象")
        trace = measured.pop("deliveries", None)
        require(_same_json(_check_backlog(trace), summary["backlog"]), "空洞核算不符")
        require(_same_json(measured, summary)
                and log == json.dumps(dict(summary, deliveries=trace), sort_keys=True),
                "随包指南摘要与预期不符")
        return {**measured, "deliveries": trace, "scope": GUIDE_SCOPE}
    process = test_log_observation(case, log)
    recovery = recovery_evidence(case, log)
    return recovery["observed"] if recovery else process


def stage_summary(rows, stage):
    """软件子集先出，随后并入两条独立的写回恢复实测。"""
    require(stage in ("software", "combined"), "未知诊断阶段")
    subset = [r for r in rows if stage == "combined" or "recovery" not in r]
    require(subset, "软件子集为空")
    require(len({row["case_id"] for row in subset}) == len(subset), "阶段汇总用例重复")
    first = subset[0]
    links = {}
    reports = []
    for row in subset:
        require(type(row["schema_version"]) is int and row["schema_version"] == SCHEMA_VERSION
                and all(row[key] == first[key] for key in ("platform", "commit", "manifest_sha256")),
                "阶段汇总版本或来源不一致")
        require(row["status"] == "passed" and type(row["exit_code"]) is int
                and row["exit_code"] == 0, "存在未通过用例")
        limit = GUIDE_TIMEOUT_SECONDS if row["target"] == GUIDE else (
            CASE_TIMEOUT_SECONDS + ELAPSED_GRACE_SECONDS)
        require(type(row["elapsed"]) in (int, float) and 0 <= row["elapsed"] <= limit,
                "阶段汇总用例耗时异常")
        validate_cleanup_receipt(row, row["cleanup_receipt"], row["sha256"])
        if "recovery" in row:
            name = row["simulation"]
            require(name not in links and _same_json(row["observed"], row["recovery"]),
                    "模拟链路重复或未恢复")
            links[name] = row["case_id"]
        reports.append({k: row[k] for k in ("case_id", "layer", "simulation", "attachment",
                                             "sha256", "elapsed", "status")})
    if stage == "combined":
        require(set(links) == {"virtual-bus", "udp-sim-ecu"}, "缺少双模拟恢复证据")
    return dict(schema_version=SCHEMA_VERSION, scope=SCOPE, stage=stage,
                commit=first["commit"], platform=first["platform"],
                manifest_sha256=first["manifest_sha256"], passed=len(reports),
                recovery_links=links, cases=reports)


def _write_stage(directory, rows, stage):
    report = stage_summary(rows, stage)
    with (directory / (stage + ".json")).open("x", encoding="utf8") as file:
        json.dump(report, file, indent=2)


def run(root, platform, commit):
    raw_package = root / platform
    require(raw_package.is_dir() and not raw_package.is_symlink(), "候选包目录无效")
    package = raw_package.resolve()
    commit_file = package / "COMMIT"
    require(commit_file.is_file() and not commit_file.is_symlink(), "候选包缺少 COMMIT")
    require(commit_file.read_text(encoding="utf8").strip() == commit, "候选包提交不匹配")
    daemon = package / executable(platform, "openaped")
    worker = package / executable(platform, "openape-script-worker")
    manifest = digest(package / "SHA256SUMS")
    cases = plan(root, platform, commit, manifest)
    verify_package_fixtures(package, cases)
    directory = root / ("diagnostics-" + platform)
    directory.mkdir()
    (directory / "plan.json").write_text(json.dumps(cases, indent=2))

    def execute(row):
        start = time.monotonic()
        target = row["target"]
        path = directory / row["attachment"]
        if target == GUIDE:
            payload, receipt = guide(package, platform, daemon)
            path.write_bytes(payload)
        else:
            binary = root / ("tests-" + platform) / executable(platform, target)
            require(digest(binary) == row["input_sha256"], "测试夹具摘要与预期结果不匹配")
            # Windows 的 WSL 共享目录不支持系统文件锁。临时状态使用执行端本地卷。
            with _isolated_scratch("openape-diag-") as (scratch, cleanup):
                env = _scratch_env(scratch)
                env.update(OPENAPE_TEST_DAEMON=str(daemon),
                           OPENAPE_TEST_WORKER=str(worker),
                           OPENAPE_TEST_SCRIPT_WORKER=str(worker),
                           OPENAPE_TEST_CLI=str(package / executable(platform, "openape")))
                with path.open("xb") as output:
                    descendants, ports = _run_test(binary, row, output, env=env)
                locks = _check_device_locks(scratch)
            receipt = cleanup_receipt(TEST_SCOPE, cleanup["entries_removed"],
                                      descendants=descendants, locks=locks, listeners=len(ports), ports=ports)
            with path.open("ab") as output:
                output.write(("\n" + resource_record(receipt) + "\n").encode("ascii"))
        row["observed"] = observed_evidence(row, path.read_text(encoding="utf8"))
        row.update(status="passed", elapsed=time.monotonic() - start, exit_code=0, sha256=digest(path))
        row["cleanup_receipt"] = dict(receipt, case_id=row["case_id"], attachment_sha256=row["sha256"])

    # 保持计划与最终结果的冻结顺序，仅将两个恢复用例推迟到第二阶段。
    for row in cases:
        if "recovery" not in row:
            execute(row)
    require(digest(package / "SHA256SUMS") == manifest, "软件子集执行期间候选包摘要发生变化")
    _write_stage(directory, cases, "software")
    for row in cases:
        if "recovery" in row:
            execute(row)
    require(digest(package / "SHA256SUMS") == manifest, "诊断期间候选包摘要发生变化")
    (directory / "results.json").write_text(json.dumps(cases, indent=2))
    _write_stage(directory, cases, "combined")
    return verify(root, platform, commit, manifest)


def verify(root, platform, commit, package_hash):
    directory = root / ("diagnostics-" + platform)
    require(not directory.is_symlink())

    def read(name):
        path = directory / name
        require(not path.is_symlink())
        return _strict_json_loads(path.read_bytes(), name)

    def validate_versions(rows, label):
        require(isinstance(rows, list) and rows, f"{label}必须是非空数组")
        for row in rows:
            require(isinstance(row, dict), f"{label}用例必须是对象")
            require(type(row.get("schema_version")) is int
                    and row["schema_version"] == SCHEMA_VERSION,
                    f"{label} schema_version 不符")

    stored_plan = read("plan.json")
    stored_rows = read("results.json")
    validate_versions(stored_plan, "plan.json")
    validate_versions(stored_rows, "results.json")
    cases = plan(root, platform, commit, package_hash)
    require(_same_json(stored_plan, cases), "诊断计划与预期不符")
    require(len(stored_rows) == len(cases), "诊断结果数量与计划不符")
    package = root / platform
    if package.exists() or package.is_symlink():
        require(package.is_dir() and not package.is_symlink(), "候选包目录无效")
        verify_package_fixtures(package.resolve(), cases)
    rows = stored_rows
    for case, row in zip(cases, rows):
        path = directory / case["attachment"]
        require(isinstance(row, dict))
        require(path.parent == directory and not path.is_symlink())
        require(path.is_file(), f"诊断附件不是普通文件: {case['case_id']}")
        require(path.stat().st_size > 0, f"诊断附件为空: {case['case_id']}")
        elapsed = row.get("elapsed")
        require(type(elapsed) in (int, float)
                and (type(elapsed) is int or math.isfinite(elapsed))
                and elapsed >= 0, "诊断用例耗时无效")
        limit = GUIDE_TIMEOUT_SECONDS if case["target"] == GUIDE else (
            CASE_TIMEOUT_SECONDS + ELAPSED_GRACE_SECONDS)
        require(elapsed <= limit, f"诊断用例超时: {case['case_id']}")
        expected_hash = digest(path)
        log = path.read_text(encoding="utf8")
        observed = observed_evidence(case, log)
        require("observed" in row, "诊断结果缺少 observed 实测")
        require(_same_json(row["observed"], observed),
                f"诊断 observed 与实际输出不符: {case['case_id']}")
        require("cleanup_receipt" in row, "诊断结果缺少独立清理回执")
        receipt = validate_cleanup_receipt(case, row["cleanup_receipt"], expected_hash)
        if case["target"] != GUIDE:
            markers = [line for line in log.splitlines() if line.startswith("OPENAPE_RESOURCES")]
            require(markers == [resource_record(receipt)], "资源复核记录与清理回执不符")
        require(_same_json(row, dict(
                    case, elapsed=elapsed, status="passed", exit_code=0,
                    sha256=expected_hash, observed=observed, cleanup_receipt=receipt)),
                f"诊断结果与预期不符: {case['case_id']}")
    expected_files = {"plan.json", "results.json", *(case["attachment"] for case in cases)}
    for stage in ("software", "combined"):
        name = stage + ".json"
        require((directory / name).is_file(), f"{stage} 阶段汇总缺失")
        require(_same_json(read(name), stage_summary(rows, stage)), f"{stage} 阶段汇总不符")
        expected_files.add(name)
    require({path.name for path in directory.iterdir()} == expected_files, "诊断目录存在未登记的附件")
    return len(cases)
