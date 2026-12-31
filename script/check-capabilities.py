#!/usr/bin/env python3
"""Validate capability and protocol registries, live MCP tools, entries and tests."""

import argparse
import json
import os
import re
import subprocess
import sys
from functools import lru_cache
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CAPABILITIES = Path("script/capabilities.json")
SCRIPT_REGISTRY = Path("crates/cli/src/script.rs")
ASSISTED_REGISTRY = Path("crates/cli/src/assisted.rs")
ACTION_REGISTRY = Path("crates/proto/src/lib.rs")
ACTION_CAPABILITY_REGISTRY = Path("crates/desktop-source/src/assist.rs")
READ_KIND_REGISTRY = Path("crates/desktop-source/src/assist_read.rs")
SHARED_UI_REGISTRY = Path("crates/ui-gpui/src/desktop/assist.rs")
HISTORY_REGISTRY = Path("crates/desktop-source/src/assist.rs")

ID_PATTERN = re.compile(r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
TOOL_PATTERN = re.compile(r"^[a-z][a-z0-9_]*$")
SYMBOL_PATTERN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$")
TEST_PATTERN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
HUMAN_KINDS = frozenset({
    "cli",
    "daemon",
    "desktop-source",
    "desktop-ui",
    "library",
    "script",
})
MCP_STATUSES = frozenset({"implemented", "gap", "exempt"})
EVENT_STATUSES = frozenset({"present", "partial", "gap"})
REQUIRED_PERMISSIONS = ("interaction_lease", "write_lease", "human_confirmation")
FIRST_TOOLS = ("session_status", "calibration_write")
FIRST_TOOL_HUMAN_ENTRY = "crates/desktop-source/src/editor.rs"
FIRST_TOOL_HUMAN_SYMBOL = "Editor::run"
ASSISTED_HUMAN_KINDS = frozenset({"desktop-source", "desktop-ui"})
MIN_CAPABILITIES = 83
MIN_IMPLEMENTED_TOOLS = 78
MAX_EXEMPT_CAPABILITIES = 5
MIN_PARTIAL_EVENT_CHAINS = 78
SHARED_EVENT_ACTIONS = {
    "propose": "IntentShown",
    "begin_step": "StepStarted",
    "takeover": "TakenOver",
    "confirm": "Confirmed",
    "reject": "Denied",
    "finish_step": "StepFinished",
    "disconnect": "Disconnected",
}
SHARED_EVENT_VALUES = {
    "propose": "intent_shown",
    "begin_step": "step_started",
    "takeover": "taken_over",
    "confirm": "confirmed",
    "reject": "denied",
    "finish_step": "step_finished",
    "disconnect": "disconnected",
}
TEST_ATTRIBUTE = re.compile(
    r"^#\[\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*(?:test|rstest|test_case)\b",
    re.DOTALL,
)
IGNORE_ATTRIBUTE = re.compile(
    r"^#\[\s*(?:ignore\b[^\]]*|cfg_attr\s*\(.*\bignore\b.*\))\s*\]$",
    re.DOTALL,
)
READ_CAPABILITY_HELPER = re.compile(
    r"^(?:crate\s*::\s*)?(?:assist_read\s*::\s*)?ReadKind\s*::\s*"
    r"([A-Z][A-Za-z0-9_]*)\s*\.\s*capability\s*\(\s*\)$"
)


def _non_empty(value):
    return isinstance(value, str) and bool(value.strip())


def _resolve(root, relative):
    if not _non_empty(relative) or Path(relative).is_absolute():
        return None
    base = root.resolve()
    path = (base / relative).resolve()
    try:
        path.relative_to(base)
    except ValueError:
        return None
    return path


def _rust_char_end(text, index):
    if index + 2 >= len(text):
        return None
    if text[index + 1] == "\\":
        cursor = index + 3
        limit = min(len(text), index + 24)
        while cursor < limit:
            if text[cursor] == "'":
                return cursor + 1
            if text[cursor] in "\r\n":
                return None
            cursor += 1
        return None
    if text[index + 2] == "'":
        return index + 3
    return None


def _mask_rust(text, mask_strings):
    """Mask Rust comments, and optionally strings, while preserving offsets."""
    output = list(text)

    def blank(start, end):
        for index in range(start, end):
            if output[index] not in "\r\n":
                output[index] = " "

    index = 0
    length = len(text)
    while index < length:
        if text.startswith("//", index):
            end = text.find("\n", index + 2)
            end = length if end < 0 else end
            blank(index, end)
            index = end
            continue
        if text.startswith("/*", index):
            depth = 1
            cursor = index + 2
            while cursor < length and depth:
                if text.startswith("/*", cursor):
                    depth += 1
                    cursor += 2
                elif text.startswith("*/", cursor):
                    depth -= 1
                    cursor += 2
                else:
                    cursor += 1
            blank(index, cursor)
            index = cursor
            continue
        if text[index] == "r":
            cursor = index + 1
            while cursor < length and text[cursor] == "#":
                cursor += 1
            if cursor < length and text[cursor] == '"':
                hashes = cursor - index - 1
                terminator = '"' + ("#" * hashes)
                end = text.find(terminator, cursor + 1)
                end = length if end < 0 else end + len(terminator)
                if mask_strings:
                    blank(index, end)
                index = end
                continue
        if text[index] == '"':
            cursor = index + 1
            while cursor < length:
                if text[cursor] == "\\":
                    cursor += 2
                    continue
                if text[cursor] == '"':
                    cursor += 1
                    break
                cursor += 1
            if mask_strings:
                blank(index, cursor)
            index = cursor
            continue
        if text[index] == "'":
            end = _rust_char_end(text, index)
            if end is not None:
                if mask_strings:
                    blank(index, end)
                index = end
                continue
        index += 1
    return "".join(output)


def _balanced_end(masked, start, opener, closer):
    depth = 0
    for index in range(start, len(masked)):
        if masked[index] == opener:
            depth += 1
        elif masked[index] == closer:
            depth -= 1
            if depth == 0:
                return index
    raise ValueError(f"未闭合的 {opener}")


@lru_cache(maxsize=512)
def _cached_source(path, modified_ns, size):
    text = Path(path).read_text(encoding="utf-8")
    return text, _mask_rust(text, mask_strings=True)


def _read_source(path):
    stat = path.stat()
    return _cached_source(str(path), stat.st_mtime_ns, stat.st_size)


def _rust_function_body(text, function):
    masked = _mask_rust(text, mask_strings=True)
    pattern = re.compile(rf"\bfn\s+{re.escape(function)}\s*\(")
    match = pattern.search(masked)
    if match is None:
        raise ValueError(f"找不到函数 {function}")
    open_paren = masked.find("(", match.start())
    close_paren = _balanced_end(masked, open_paren, "(", ")")
    open_brace = masked.find("{", close_paren + 1)
    if open_brace < 0:
        raise ValueError(f"函数 {function} 没有函数体")
    close_brace = _balanced_end(masked, open_brace, "{", "}")
    return text[open_brace + 1:close_brace]


def _json_macro_objects(body, label):
    masked = _mask_rust(body, mask_strings=True)
    objects = []
    for match in re.finditer(r"\bjson\s*!\s*\(", masked):
        open_paren = masked.find("(", match.start())
        close_paren = _balanced_end(masked, open_paren, "(", ")")
        payload = _mask_rust(
            body[open_paren + 1:close_paren],
            mask_strings=False,
        ).strip()
        normalized = []
        in_string = False
        escaped = False
        for index, char in enumerate(payload):
            if in_string:
                normalized.append(char)
                if escaped:
                    escaped = False
                elif char == "\\":
                    escaped = True
                elif char == '"':
                    in_string = False
                continue
            if char == '"':
                in_string = True
                normalized.append(char)
                continue
            if char == ",":
                cursor = index + 1
                while cursor < len(payload) and payload[cursor].isspace():
                    cursor += 1
                if cursor < len(payload) and payload[cursor] in "}]":
                    continue
            normalized.append(char)
        try:
            value = json.loads("".join(normalized))
        except json.JSONDecodeError as exc:
            raise ValueError(f"{label} 含无法解析的 json! 对象: {exc}") from exc
        if not isinstance(value, dict):
            raise ValueError(f"{label} 的 json! 必须是对象")
        objects.append(value)
    return objects


def _snake_case(name):
    first = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", name)
    return re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", first).lower()


def _action_variants(text):
    masked = _mask_rust(text, mask_strings=True)
    match = re.search(r"\bpub\s+enum\s+AssistedAction\b", masked)
    if match is None:
        raise ValueError("找不到 AssistedAction")
    prefix = text[max(0, match.start() - 500):match.start()]
    if not re.search(r'rename_all\s*=\s*"snake_case"', prefix):
        raise ValueError("AssistedAction 未声明 serde snake_case 命名")
    open_brace = masked.find("{", match.end())
    if open_brace < 0:
        raise ValueError("AssistedAction 没有枚举体")
    close_brace = _balanced_end(masked, open_brace, "{", "}")
    body = masked[open_brace + 1:close_brace]
    variants = []
    brace = paren = bracket = 0
    at_start = True
    index = 0
    while index < len(body):
        char = body[index]
        if char == "{":
            brace += 1
        elif char == "}":
            brace -= 1
        elif char == "(":
            paren += 1
        elif char == ")":
            paren -= 1
        elif char == "[":
            bracket += 1
        elif char == "]":
            bracket -= 1
        if brace == paren == bracket == 0:
            if char == ",":
                at_start = True
                index += 1
                continue
            if at_start and (char.isalpha() or char == "_"):
                end = index + 1
                while end < len(body) and (
                    body[end].isalnum() or body[end] == "_"
                ):
                    end += 1
                token = body[index:end]
                if token[0].isupper():
                    variants.append(token)
                at_start = False
                index = end
                continue
        index += 1
    if not variants:
        raise ValueError("AssistedAction 没有枚举变体")
    return variants


def _pattern_literal_names(pattern):
    commentless = _mask_rust(pattern, mask_strings=False)
    names = []
    expect_literal = True
    index = 0
    while index < len(commentless):
        while index < len(commentless) and commentless[index].isspace():
            index += 1
        if index == len(commentless):
            break
        if not expect_literal:
            if commentless[index] != "|":
                return []
            expect_literal = True
            index += 1
            continue
        if commentless[index] != '"':
            return []
        cursor = index + 1
        escaped = False
        while cursor < len(commentless):
            char = commentless[cursor]
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                break
            cursor += 1
        if cursor == len(commentless):
            return []
        try:
            name = json.loads(commentless[index:cursor + 1])
        except json.JSONDecodeError:
            return []
        if not isinstance(name, str) or not TOOL_PATTERN.fullmatch(name):
            return []
        names.append(name)
        expect_literal = False
        index = cursor + 1
    if not names or expect_literal:
        return []
    return names


def _match_name_dispatch_names(body):
    masked = _mask_rust(body, mask_strings=True)
    match = re.search(r"\bmatch\s+name\s*\{", masked)
    if match is None:
        raise ValueError("call_tool 找不到 match name")
    open_brace = match.end() - 1
    close_brace = _balanced_end(masked, open_brace, "{", "}")
    dispatched = set()
    pattern_start = open_brace + 1
    pattern_phase = True
    delimiters = []
    index = pattern_start
    while index < close_brace:
        char = masked[index]
        if (
            pattern_phase
            and not delimiters
            and masked.startswith("=>", index)
        ):
            dispatched.update(_pattern_literal_names(body[pattern_start:index]))
            # Rust 允许块表达式分支省略逗号。跳过整个块，避免把下一条
            # 模式吞入当前表达式，也不采集块内嵌套 match 的字面量。
            index += 2
            while index < close_brace and masked[index].isspace():
                index += 1
            if index < close_brace and masked[index] == "{":
                index = _balanced_end(masked, index, "{", "}") + 1
                while index < close_brace and masked[index].isspace() and body[index].isspace():
                    index += 1
                if index < close_brace and masked[index] == ",":
                    index += 1
                pattern_start = index
            else:
                pattern_phase = False
            continue
        if char in "({[":
            delimiters.append(char)
        elif char in ")}]":
            expected = {"}": "{", ")": "(", "]": "["}[char]
            if delimiters and delimiters[-1] == expected:
                delimiters.pop()
        if (
            not pattern_phase
            and not delimiters
            and char == ","
        ):
            pattern_phase = True
            pattern_start = index + 1
        index += 1
    return dispatched


def _mask_rust_tokens(text):
    masked = list(_mask_rust(text, mask_strings=True))
    literal_source = _mask_rust(text, mask_strings=False)
    for index, char in enumerate(masked):
        if char == " " and literal_source[index] != " ":
            masked[index] = "x"
    return "".join(masked)


def _skip_rust_space(masked, index, limit):
    while index < limit and masked[index].isspace():
        index += 1
    return index


def _match_arms(body, scrutinee, *, literal_patterns=False):
    masked = _mask_rust_tokens(body)
    match = re.search(rf"\bmatch\s+{re.escape(scrutinee)}\s*\{{", masked)
    if match is None:
        raise ValueError(f"找不到 match {scrutinee}")
    open_brace = match.end() - 1
    close_brace = _balanced_end(masked, open_brace, "{", "}")
    arms = []
    index = open_brace + 1
    while True:
        index = _skip_rust_space(masked, index, close_brace)
        if index >= close_brace:
            break
        arm_start = index
        delimiters = []
        arrow = -1
        while index < close_brace:
            if not delimiters and masked.startswith("=>", index):
                arrow = index
                break
            char = masked[index]
            if char in "({[":
                delimiters.append(char)
            elif char in ")}]" and delimiters:
                expected = {"}": "{", ")": "(", "]": "["}[char]
                if delimiters[-1] == expected:
                    delimiters.pop()
            index += 1
        if arrow < 0:
            raise ValueError(f"match {scrutinee} 分支缺少 =>")
        pattern = (body if literal_patterns else masked)[arm_start:arrow].strip()
        index = _skip_rust_space(masked, arrow + 2, close_brace)
        expr_start = index
        if index < close_brace and masked[index] == "{":
            expr_end = _balanced_end(masked, index, "{", "}") + 1
            index = expr_end
        else:
            delimiters = []
            while index < close_brace:
                char = masked[index]
                if not delimiters and char == ",":
                    break
                if char in "({[":
                    delimiters.append(char)
                elif char in ")}]" and delimiters:
                    expected = {"}": "{", ")": "(", "]": "["}[char]
                    if delimiters[-1] == expected:
                        delimiters.pop()
                index += 1
            expr_end = index
        arms.append((
            pattern,
            body[expr_start:expr_end].strip(),
            masked[expr_start:expr_end].strip(),
        ))
        index = _skip_rust_space(masked, index, close_brace)
        if index < close_brace and masked[index] == ",":
            index += 1
    return arms


def _rust_string_value(text):
    masked = _mask_rust(text, mask_strings=False).strip()
    if not masked.startswith('"') or not masked.endswith('"'):
        return None
    try:
        value = json.loads(masked)
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, str) else None


def _read_kind_capability_map(text):
    body = _rust_function_body(text, "capability")
    result = {}
    for pattern, expression, _ in _match_arms(body, "self"):
        if re.search(r"\bif\b", pattern):
            raise ValueError("ReadKind::capability 不允许带守卫分支")
        variants = re.findall(
            r"\bSelf\s*::\s*([A-Z][A-Za-z0-9_]*)", pattern
        )
        if not variants:
            raise ValueError("ReadKind::capability 含无法识别的匹配分支")
        value = _rust_string_value(expression)
        if not isinstance(value, str) or not ID_PATTERN.fullmatch(value):
            raise ValueError("ReadKind::capability 必须直接返回稳定能力 ID")
        for variant in variants:
            if variant in result:
                raise ValueError(f"ReadKind::capability 重复映射 {variant}")
            result[variant] = value
    if not result:
        raise ValueError("ReadKind::capability 没有匹配分支")
    return result


def _action_capability_map(text, read_capabilities):
    body = _rust_function_body(text, "capability")
    result = {}
    for pattern, expression, masked_expression in _match_arms(body, "self.action"):
        if re.search(r"\bif\b", pattern):
            raise ValueError("AssistedAction::capability 不允许带守卫分支")
        variants = re.findall(
            r"\bAssistedAction\s*::\s*([A-Z][A-Za-z0-9_]*)", pattern
        )
        if not variants:
            raise ValueError("AssistedAction::capability 含无法识别的匹配分支")
        value = _rust_string_value(expression)
        if value is None:
            compact = masked_expression
            if compact.startswith("{") and compact.endswith("}"):
                compact = compact[1:-1].strip()
            helper = READ_CAPABILITY_HELPER.fullmatch(compact)
            if helper is None or helper.group(1) not in read_capabilities:
                raise ValueError("AssistedAction::capability 含无法解析的能力映射")
            value = read_capabilities[helper.group(1)]
        if not ID_PATTERN.fullmatch(value):
            raise ValueError("AssistedAction::capability 必须映射稳定能力 ID")
        for variant in variants:
            if variant in result:
                raise ValueError(f"AssistedAction::capability 重复映射 {variant}")
            result[variant] = value
    if not result:
        raise ValueError("AssistedAction::capability 没有匹配分支")
    return result


def _require_history_helpers(capture):
    code = re.sub(r"\s+", "", _mask_rust(capture, mask_strings=True))
    for part in ("letaction=crate::history::action_name(entry.action);",
                 "letsource=crate::history::source_name(entry.actor.source);"):
        if part not in code:
            raise ValueError(f"capture 缺少事件路径 {part}")


def _audit_names(source, name, enum):
    body = _rust_function_body(source, name + "_name")
    mapped = {}
    for pattern, expression, _ in _match_arms(body, name):
        variant = re.fullmatch(rf"{enum}\s*::\s*([A-Z]\w*)", pattern)
        value = _rust_string_value(expression)
        if not variant or value is None or variant[1] in mapped:
            raise ValueError(f"审计枚举映射无效 {pattern}")
        mapped[variant[1]] = value
    return mapped


def _shared_event_chain(root):
    """Read the shared UI calls and their business-audit serialization map."""
    ui_path = _resolve(root, SHARED_UI_REGISTRY.as_posix())
    history_path = _resolve(root, HISTORY_REGISTRY.as_posix())
    if ui_path is None or not ui_path.is_file():
        raise ValueError(f"找不到共享 UI 事件入口 {SHARED_UI_REGISTRY.as_posix()}")
    if history_path is None or not history_path.is_file():
        raise ValueError(f"找不到共享审计映射 {HISTORY_REGISTRY.as_posix()}")

    ui_masked = _mask_rust(ui_path.read_text(encoding="utf-8"), mask_strings=True)
    ui_masked = ui_masked.split("#[cfg(test)]", 1)[0]
    ui_calls = {
        method: bool(re.search(rf"\bsafety\s*\.\s*{method}\s*\(", ui_masked))
        for method in SHARED_EVENT_ACTIONS
    }
    capture = _rust_function_body(_read_source(history_path)[0].split("#[cfg(test)]", 1)[0], "capture")
    _require_history_helpers(capture)
    names = _resolve(root, "crates/desktop-source/src/history.rs")
    if names is None or not names.is_file():
        raise ValueError("缺少审计枚举映射")
    source = _read_source(names)[0].split("#[cfg(test)]", 1)[0]
    mapped = _audit_names(source, "action", "AuditAction")
    actors = _audit_names(source, "source", "Source")
    for actor in ("Ai", "Human", "Script", "System"):
        if actors.get(actor) != actor.lower():
            raise ValueError(f"审计来源映射无效 Source::{actor}")
    return {
        "ui_calls": ui_calls,
        "audit_mapping": {
            method: mapped.get(action)
            for method, action in SHARED_EVENT_ACTIONS.items()
        },
    }


def _validate_shared_event_chain(root, errors):
    try:
        chain = _shared_event_chain(root)
    except (OSError, UnicodeError, ValueError) as exc:
        errors.append(f"共享 UI 事件链无法读取: {exc}")
        return
    for method, action in SHARED_EVENT_ACTIONS.items():
        if chain["ui_calls"].get(method) is not True:
            errors.append(f"共享 UI 事件链缺少 Safety::{method} 调用")
        if chain["audit_mapping"].get(method) != SHARED_EVENT_VALUES[method]:
            errors.append(
                f"共享 UI 事件链 AuditAction::{action} 业务映射无效"
            )


MCP_LOG_REGISTRY = Path("crates/cli/src/script/mcp.rs")
LOCAL_EVENT_TOOLS = {
    "diagnostics_doctor": "diagnostics.doctor",
    "script_capabilities": "script.capabilities",
    "script_check": "script.check",
    "script_verify": "script.verify",
    "script_samples": "script.samples",
    "adapter_vector_cases": "script.vector_cases",
    "script_probe": "script.probe",
}


@lru_cache(maxsize=8)
def _event_routes(ui, history, read, script, log):
    """按生产分发链推导证据上限，不能从清单自证。"""
    def require(source, function, *parts):
        body = _mask_rust(_rust_function_body(source, function), mask_strings=True)
        code = re.sub(r"\s+", "", body)
        for part in parts:
            if part not in code:
                raise ValueError(f"{function} 缺少事件路径 {part}")

    require(log, "handle_request", "letresult=dispatch(request);", "append_session_log(method,request,outcome)")
    require(log, "read_resource", "session_log_text()")
    require(history, "capture", "letaudit=safety.audit();", "entry.seq", "entry.operation.map(")
    _require_history_helpers(_rust_function_body(history, "capture"))
    require(log, "append_session_log", "entries.push_back(SessionLogEntry{", "registered_tool(request)")
    require(log, "registered_tool", "tool_list()", ".find(|s|s.as_str()==name)")
    require(history, "assist_intent", "capability:capability.to_owned()", "actor:Actor::ai(")
    require(ui, "invite", "letcapability=intent.capability()", "panel.safety.propose(",
            "intent.operation_intent(id,label.clone(),parameters)")
    require(history, "operation_intent", "assist_intent(id,capability,", "self.scalar_change()", "self.raw_change()", "self.batch_changes()")
    require(ui, "decide", "panel.safety.confirm(", "panel.safety.reject(",
            "panel.safety.begin_step(", "panel.safety.finish_step(", "intent.approve(")
    require(ui, "assist_bar", "panel.safety.takeover(")
    require(ui, "diagnostics_bar", ".on_click(", "view.query_local(kind,title,cx)")
    require(ui, "query_local", "assist_intent(id,kind.capability(),", "intent.actor=human()",
            "panel.safety.propose(", "panel.safety.begin_step(", "assist_read::read(port,kind)",
            "panel.safety.finish_step(")
    require(history, "approve", "self.read_kind()", "assist_read::read(port,kind)")

    assisted = set()
    for pattern, _, expr in _match_arms(_rust_function_body(script, "call_tool"), "name",
                                        literal_patterns=True):
        if re.match(r"crate\s*::\s*assisted\s*::\s*call\s*\(\s*name\s*,\s*arguments\s*,", expr):
            assisted.update(_pattern_literal_names(pattern))
    kinds = _read_kind_capability_map(read)
    action_ids = _action_capability_map(history, kinds)
    routes = {name: (cap_id, "session_log") for name, cap_id in LOCAL_EVENT_TOOLS.items()}
    for variant, cap_id in action_ids.items():
        tool = _snake_case(variant)
        if tool not in assisted:
            raise ValueError(f"{tool} 未分发至桌面协作审批")
        routes[tool] = (cap_id, "desktop_approval")
    bar = _mask_rust(_rust_function_body(ui, "diagnostics_bar"), mask_strings=True)
    buttons = re.search(r"for\s*\(\s*kind\s*,\s*title\s*\)\s*in\s*\[(.*?)\]", bar, re.S)
    visible = re.findall(r"\(\s*ReadKind\s*::\s*(\w+)\s*,", buttons[1] if buttons else "")
    queries = {}
    for pattern, _, expr in _match_arms(_rust_function_body(history, "read_kind"), "&self.action"):
        action = re.fullmatch(r"AssistedAction\s*::\s*(\w+)\s*\{\s*\}", pattern)
        if action:
            kind = re.fullmatch(r"Some\(ReadKind::(\w+)\)", re.sub(r"\s+", "", expr).strip("{}"))
            if kind is None or action[1] in queries:
                raise ValueError(f"{action[1]} 只读分发无效")
            queries[action[1]] = kind[1]
    # MemoryRead 有地址/长度参数，不走无参诊断栏。
    for kind, cap_id in kinds.items():
        if kind == "MemoryRead":
            continue
        if visible.count(kind) != 1:
            raise ValueError(f"{cap_id} 人工查询按钮缺失或重复")
        if queries.get(kind) != kind or action_ids.get(kind) != cap_id:
            raise ValueError(f"{cap_id} 人工与 MCP 查询分发不一致")
        routes[_snake_case(kind)] = (cap_id, "desktop_query")
    return routes


APPROVAL_MATRIX = ("crates/desktop-source/tests/desktop_session.rs",
                   "all_desktop_tools_reconcile_manual_denial_and_takeover_with_mcp")
QUERY_MATRIX = ("crates/desktop-source/tests/assisted_queries.rs",
                "desktop_queries_match_approved_stdio_results_errors_permissions_and_audit")
LOCAL_MATRIX = ("crates/cli/tests/mcp_resources_prompts.rs",
                "local_session_tools_match_cli_results_permissions_and_redacted_log")
LOCAL_FAILURES = (LOCAL_MATRIX[0], "local_script_failures_match_cli_diagnostics_and_session_outcomes")
EVENT_TESTS = {
    "desktop_approval": (APPROVAL_MATRIX,),
    "desktop_query": (APPROVAL_MATRIX, QUERY_MATRIX),
    "session_log": (LOCAL_MATRIX, LOCAL_FAILURES),
}


def _approval_cases(root, routes):
    source = root / "crates/desktop-source/tests/support/approval.jsonl"
    rows = [json.loads(line) for line in source.read_text(encoding="utf-8").splitlines()]
    expected = {(name, cap) for name, (cap, route) in routes.items() if route != "session_log"}
    actual = set()
    for row in rows:
        if (not isinstance(row, dict) or not isinstance(row.get("arguments"), dict)
                or not isinstance(row.get("name"), str) or not isinstance(row.get("capability"), str)):
            raise ValueError("审批夹具字段无效")
        actual.add((row["name"], row["capability"]))
    if len(rows) != len(expected) or actual != expected:
        raise ValueError("审批夹具与实际桌面分发集合不符")


def _run_event_tests(root, binary):
    """仅接受本轮成功执行的具名测试，零匹配、忽略和提前退出均失败。"""
    for path, name in (APPROVAL_MATRIX, QUERY_MATRIX, LOCAL_MATRIX, LOCAL_FAILURES):
        crate = "openape-" + Path(path).parts[1]
        command = ["cargo", "test", "--locked", "-p", crate, "--test", Path(path).stem,
                   name, "--", "--exact", "--format", "pretty"]
        result = subprocess.run(command, cwd=root, env={**os.environ, "OPENAPE_TEST_CLI": str(binary.resolve())},
                                text=True, encoding="utf-8", stdout=subprocess.PIPE, timeout=600)
        if result.returncode or f"test {name} ... ok" not in result.stdout.splitlines():
            raise ValueError(f"操作事件对账未通过 {name}: {result.stdout[-2000:]}")
        print(f"PASS: {name}")


def _check_event_routes(root, capabilities, errors):
    try:
        routes = _event_routes(*(
            _read_source(root / path)[0].split("#[cfg(test)]", 1)[0]
            for path in (SHARED_UI_REGISTRY, HISTORY_REGISTRY, READ_KIND_REGISTRY,
                         SCRIPT_REGISTRY, MCP_LOG_REGISTRY)
        ))
        _approval_cases(root, routes)
    except (OSError, UnicodeError, ValueError) as exc:
        errors.append(f"操作事件路径无法核验: {exc}")
        return
    for cap in capabilities:
        if not isinstance(cap, dict) or not isinstance(cap.get("operation_events"), dict):
            continue
        events, mcp = cap["operation_events"], cap.get("mcp")
        if not isinstance(mcp, dict):
            continue
        cap_id = cap.get("id")
        if mcp.get("status") == "exempt":
            if events.get("status") != "gap" or "route" in events:
                errors.append(f"{cap_id} 纯视觉豁免不得计入操作事件覆盖")
            continue
        tool = mcp.get("tool")
        if not isinstance(tool, str):
            continue
        route = events.get("route")
        if routes.get(tool) != (cap_id, route):
            errors.append(f"{cap_id} 的操作事件路径与生产分发不一致: {tool}")
        human = cap.get("human")
        if route == "desktop_query" and not (isinstance(human, list) and any(
            isinstance(h, dict) and h.get("kind") == "desktop-ui"
            and h.get("entry") == SHARED_UI_REGISTRY.as_posix()
            and h.get("symbol") == "Workspace::query_local" for h in human
        )):
            errors.append(f"{cap_id} 缺少人工查询事件入口")
        required = list(EVENT_TESTS.get(route, ())) if isinstance(route, str) else []
        if events.get("status") == "present" and (
            not required or events.get("verified_by") != [name for _, name in required]
        ):
            errors.append(f"{cap_id} 缺少对应事件对账证据，禁止标记 present")
        if route == "session_log":
            required.append(("crates/cli/tests/mcp_resources_prompts.rs", "mcp_session_log_is_bounded"))
        if cap_id == "script.host_runtime":
            required.append(("crates/desktop-source/tests/assisted_script.rs",
                             "mcp_stdio_script_session_rejects_bad_candidates_and_restores_source"))
        if cap_id == "calibration.batch_write":
            cli = cap.get("cli")
            if not isinstance(cli, list) or not any(
                isinstance(item, dict) and item.get("kind") == "cli"
                and item.get("entry") == "crates/cli/src/calibration.rs"
                and item.get("symbol") == "write_batch_via_daemon"
                and isinstance(item.get("command"), str)
                and re.search(r"\bopenape\s+--via-daemon=\S+\s+write-batch\s+--set\s+", item["command"])
                for item in cli
            ):
                errors.append(f"{cap_id} 缺少 CLI write-batch 入口")
            required.extend([
                ("crates/cli/src/calibration.rs", "invalid_batch_is_rejected_before_any_lease_request"),
                ("crates/cli/tests/lease_via_daemon.rs", "batch_cli_and_mcp_processes_keep_four_faults_without_retry"),
                ("crates/cli/tests/lease_via_daemon.rs", "batch_cli_sends_one_rpc_and_treats_lost_receipt_as_unknown"),
                ("crates/desktop-source/tests/editor.rs", "editor_and_approved_mcp_batch_share_four_loopback_failures"),
                ("crates/desktop-source/tests/dual_channel/assisted.rs", "manual_staging_and_approved_batch_reject_same_range_without_writing"),
            ])
        if cap_id == "session.operation_history":
            required.append(("crates/cli/tests/assisted.rs", "history_gap_stops_mcp_and_requires_a_new_invitation"))
            required.extend(("crates/desktop-source/src/assist/assist_feed.rs", name) for name in (
                "approved_server_stops_at_gap_before_sending_later_events",
                "approved_server_honors_stop_before_request",
            ))
        tests = cap.get("tests")
        for path, name in required:
            if not isinstance(tests, list) or not any(
                isinstance(t, dict) and t.get("path") == path and t.get("name") == name for t in tests
            ):
                errors.append(f"{cap_id} 缺少操作事件测试映射 {name}")


def load_registry(root):
    root = Path(root)
    script_path = _resolve(root, SCRIPT_REGISTRY.as_posix())
    assisted_path = _resolve(root, ASSISTED_REGISTRY.as_posix())
    action_path = _resolve(root, ACTION_REGISTRY.as_posix())
    capability_path = _resolve(root, ACTION_CAPABILITY_REGISTRY.as_posix())
    read_kind_path = _resolve(root, READ_KIND_REGISTRY.as_posix())
    if script_path is None or not script_path.is_file():
        raise ValueError(f"找不到 MCP 注册表 {SCRIPT_REGISTRY.as_posix()}")
    if assisted_path is None or not assisted_path.is_file():
        raise ValueError(f"找不到协作注册表 {ASSISTED_REGISTRY.as_posix()}")
    if action_path is None or not action_path.is_file():
        raise ValueError(f"找不到业务动作注册表 {ACTION_REGISTRY.as_posix()}")
    if capability_path is None or not capability_path.is_file():
        raise ValueError(f"找不到动作能力映射 {ACTION_CAPABILITY_REGISTRY.as_posix()}")
    if read_kind_path is None or not read_kind_path.is_file():
        raise ValueError(f"找不到只读能力映射 {READ_KIND_REGISTRY.as_posix()}")

    script_text = script_path.read_text(encoding="utf-8")
    assisted_text = assisted_path.read_text(encoding="utf-8")
    action_text = action_path.read_text(encoding="utf-8")
    capability_text = capability_path.read_text(encoding="utf-8")
    read_kind_text = read_kind_path.read_text(encoding="utf-8")
    script_tools = _rust_function_body(script_text, "tool_list")
    assisted_tools = _rust_function_body(assisted_text, "tools")
    call_tool = _rust_function_body(script_text, "call_tool")

    script_objects = _json_macro_objects(script_tools, "script.rs tool_list")
    assisted_objects = _json_macro_objects(assisted_tools, "assisted.rs tools")
    if not re.search(
        r"list\s*\.\s*extend\s*\(\s*crate\s*::\s*assisted\s*::\s*tools\s*\(\s*\)\s*\)",
        _mask_rust(script_tools, mask_strings=True),
    ):
        raise ValueError("script.rs tool_list 未接入 crate::assisted::tools()")

    assisted_names = [entry.get("name") for entry in assisted_objects]
    if not all(
        isinstance(name, str) and TOOL_PATTERN.fullmatch(name)
        for name in assisted_names
    ):
        raise ValueError("assisted.rs tools 含无效工具名")
    action_variants = _action_variants(action_text)
    action_names = [_snake_case(name) for name in action_variants]
    read_capabilities = _read_kind_capability_map(read_kind_text)
    variant_capabilities = _action_capability_map(
        capability_text,
        read_capabilities,
    )
    if set(variant_capabilities) != set(action_variants):
        raise ValueError("AssistedAction::capability 映射与协议动作枚举不一致")
    action_capabilities = {
        _snake_case(variant): capability
        for variant, capability in variant_capabilities.items()
    }
    dispatched = _match_name_dispatch_names(call_tool)
    return {
        "tools": [*script_objects, *assisted_objects],
        "assisted_tools": assisted_names,
        "action_tools": action_names,
        "action_capabilities": action_capabilities,
        "dispatched": dispatched,
    }


def _symbol_present(text, symbol):
    return _symbol_present_masked(_mask_rust(text, mask_strings=True), symbol)


def _symbol_present_masked(masked, symbol):
    if not isinstance(symbol, str) or not SYMBOL_PATTERN.fullmatch(symbol):
        return False
    if "::" in symbol:
        owner, method = symbol.split("::", 1)
        for match in re.finditer(r"\bimpl\b[^{;]*\{|\btrait\s+\w+\b[^{]*\{", masked):
            signature = match.group(0)
            if signature.startswith("impl"):
                target = re.split(r"\bfor\b", signature, maxsplit=1)[-1]
            else:
                target = signature
            if not re.search(rf"\b{re.escape(owner)}\b", target):
                continue
            open_brace = match.end() - 1
            close_brace = _balanced_end(masked, open_brace, "{", "}")
            body = masked[open_brace + 1:close_brace]
            if re.search(rf"\bfn\s+{re.escape(method)}\b", body):
                return True
        return False
    return bool(
        re.search(
            rf"\b(?:fn|struct|enum|trait|type)\s+{re.escape(symbol)}\b",
            masked,
        )
    )


def _preceding_attributes(masked_prefix, start):
    attributes = []
    position = start
    while True:
        while position > 0 and masked_prefix[position - 1].isspace():
            position -= 1
        if position == 0 or masked_prefix[position - 1] != "]":
            return attributes
        end = position
        depth = 1
        cursor = position - 1
        while cursor > 0 and depth:
            cursor -= 1
            if masked_prefix[cursor] == "]":
                depth += 1
            elif masked_prefix[cursor] == "[":
                depth -= 1
        if depth or cursor == 0 or masked_prefix[cursor - 1] != "#":
            return attributes
        attributes.append(masked_prefix[cursor - 1:end])
        position = cursor - 1


def _has_preceding_test_attribute(masked_prefix, start):
    return any(
        TEST_ATTRIBUTE.match(attribute)
        for attribute in _preceding_attributes(masked_prefix, start)
    )


def _test_state_masked(masked, name):
    if not isinstance(name, str) or not TEST_PATTERN.fullmatch(name):
        return None
    ignored = False
    for match in re.finditer(rf"\bfn\s+{re.escape(name)}\b", masked):
        line_start = masked.rfind("\n", 0, match.start()) + 1
        modifiers = masked[line_start:match.start()].strip()
        if modifiers and not re.fullmatch(
            r"(?:(?:pub(?:\s*\([^)]*\))?|async|unsafe|const|extern)\s*)*",
            modifiers,
        ):
            continue
        prefix = masked[:line_start].rstrip()
        attributes = _preceding_attributes(prefix, len(prefix))
        if not any(TEST_ATTRIBUTE.match(attribute) for attribute in attributes):
            continue
        if any(IGNORE_ATTRIBUTE.match(attribute) for attribute in attributes):
            ignored = True
            continue
        return "present"
    return "ignored" if ignored else None


def _test_present(text, name):
    return _test_present_masked(_mask_rust(text, mask_strings=True), name)


def _test_present_masked(masked, name):
    return _test_state_masked(masked, name) == "present"


def _canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def _validate_entry(root, entry, label, errors):
    if not isinstance(entry, dict):
        errors.append(f"{label}: 入口必须是对象")
        return
    kind = entry.get("kind")
    if not isinstance(kind, str) or kind not in HUMAN_KINDS:
        errors.append(f"{label}: 未知入口类型 {kind!r}")
    path = _resolve(root, entry.get("entry"))
    if path is None or not path.is_file():
        errors.append(f"{label}: 入口文件不存在或越出仓库 {entry.get('entry')!r}")
        return
    symbol = entry.get("symbol")
    if not SYMBOL_PATTERN.fullmatch(symbol or ""):
        errors.append(f"{label}: 符号格式无效 {symbol!r}")
        return
    try:
        _, masked = _read_source(path)
    except OSError as exc:
        errors.append(f"{label}: 无法读取 {entry.get('entry')}: {exc}")
        return
    if not _symbol_present_masked(masked, symbol):
        errors.append(f"{label}: 入口 {entry.get('entry')} 中找不到符号 {symbol}")
    if not _non_empty(entry.get("detail")):
        errors.append(f"{label}: 缺少入口说明 detail")


def _validate_test(root, test, label, errors):
    if not isinstance(test, dict):
        errors.append(f"{label}: 测试映射必须是对象")
        return
    path = _resolve(root, test.get("path"))
    if path is None or not path.is_file():
        errors.append(f"{label}: 测试文件不存在或越出仓库 {test.get('path')!r}")
        return
    name = test.get("name")
    if not TEST_PATTERN.fullmatch(name or ""):
        errors.append(f"{label}: 测试名格式无效 {name!r}")
        return
    try:
        _, masked = _read_source(path)
    except OSError as exc:
        errors.append(f"{label}: 无法读取 {test.get('path')}: {exc}")
        return
    state = _test_state_masked(masked, name)
    if state == "ignored":
        errors.append(f"{label}: {test.get('path')} 中测试 {name} 被忽略")
    elif state != "present":
        errors.append(f"{label}: {test.get('path')} 中找不到测试 {name}")


def _validate_contract(contract, label, errors):
    if not isinstance(contract, dict):
        errors.append(f"{label}: contract 必须是对象")
        return
    for key in ("input", "result"):
        if not _non_empty(contract.get(key)):
            errors.append(f"{label}: contract.{key} 不能为空")
    errors_list = contract.get("errors")
    if (
        not isinstance(errors_list, list)
        or not errors_list
        or not all(_non_empty(item) for item in errors_list)
    ):
        errors.append(f"{label}: contract.errors 须为非空字符串列表")


def _validate_permissions(permissions, label, errors):
    if not isinstance(permissions, dict):
        errors.append(f"{label}: permissions 必须是对象")
        return
    for key in REQUIRED_PERMISSIONS:
        if not isinstance(permissions.get(key), bool):
            errors.append(f"{label}: permissions.{key} 必须是布尔值")
    if not _non_empty(permissions.get("notes")):
        errors.append(f"{label}: permissions.notes 不能为空")


def _validate_events(events, label, errors):
    if not isinstance(events, dict):
        errors.append(f"{label}: operation_events 必须是对象")
        return
    status = events.get("status")
    if not isinstance(status, str) or status not in EVENT_STATUSES:
        errors.append(f"{label}: operation_events.status 无效 {status!r}")
    if not _non_empty(events.get("current")):
        errors.append(f"{label}: operation_events.current 不能为空")
    if status in ("partial", "gap"):
        for key in ("gap", "owner", "note"):
            if not _non_empty(events.get(key)):
                errors.append(f"{label}: operation_events.{key} 不能为空")
    elif status == "present":
        if _non_empty(events.get("gap")):
            errors.append(f"{label}: operation_events.gap 在 present 状态必须为空")


def _validate_special_schema(tool, schema, label, errors):
    if not isinstance(schema, dict):
        errors.append(f"{label}: inputSchema 必须是对象")
        return
    if schema.get("type") != "object":
        errors.append(f"{label}: inputSchema.type 必须是 object")
    if not isinstance(schema.get("properties"), dict):
        errors.append(f"{label}: inputSchema.properties 必须是对象")
    if tool == "session_status":
        if schema.get("properties") != {}:
            errors.append(f"{label}: session_status 必须无参数")
        if schema.get("additionalProperties") is not False:
            errors.append(f"{label}: session_status 必须禁用额外参数")
        if schema.get("required") not in (None, []):
            errors.append(f"{label}: session_status 不得声明必需参数")
    elif tool == "calibration_write":
        properties = schema.get("properties")
        expected = {
            "symbol": {"type": "string"},
            "expected": {"type": "number"},
            "value": {"type": "number"},
        }
        if properties != expected:
            errors.append(
                f"{label}: calibration_write 参数须恰为 symbol:string/expected:number/value:number"
            )
        required = schema.get("required")
        if (
            not isinstance(required, list)
            or len(required) != 3
            or not all(isinstance(item, str) for item in required)
            or set(required) != set(expected)
        ):
            errors.append(
                f"{label}: calibration_write 必须且只能要求 symbol/expected/value 三个参数"
            )
        if schema.get("additionalProperties") is not False:
            errors.append(f"{label}: calibration_write 必须禁用额外参数")


def _validate_capability(root, cap, seen_ids, declared_tools, errors):
    if not isinstance(cap, dict):
        errors.append("能力条目必须是对象")
        return
    raw_id = cap.get("id")
    if not isinstance(raw_id, str) or not ID_PATTERN.fullmatch(raw_id):
        errors.append(f"能力 ID 非法: {raw_id!r}")
        cap_id = repr(raw_id)
    else:
        cap_id = raw_id
        if raw_id in seen_ids:
            errors.append(f"能力 ID 重复: {raw_id}")
        seen_ids.add(raw_id)
    label = f"能力 {cap_id}"

    domain = cap.get("domain")
    if not _non_empty(domain):
        errors.append(f"{label}: 缺少 domain")
    elif isinstance(raw_id, str) and raw_id.split(".", 1)[0] != domain:
        errors.append(f"{label}: domain {domain!r} 与 ID 首段不一致")
    for key in ("title", "summary"):
        if not _non_empty(cap.get(key)):
            errors.append(f"{label}: {key} 不能为空")

    human = cap.get("human")
    if not isinstance(human, list):
        errors.append(f"{label}: human 必须是列表")
    elif not human:
        if cap.get("human_gap") != "P10.14":
            errors.append(f"{label}: 缺少人工入口时必须登记 human_gap=P10.14")
        if not _non_empty(cap.get("human_note")):
            errors.append(f"{label}: 缺少人工入口时必须说明 human_note")
    else:
        for index, entry in enumerate(human):
            _validate_entry(root, entry, f"{label} human[{index}]", errors)

    cli = cap.get("cli")
    if not isinstance(cli, list):
        errors.append(f"{label}: cli 必须是列表")
    elif not cli:
        if not _non_empty(cap.get("cli_note")):
            errors.append(f"{label}: cli 为空时必须说明 cli_note")
    else:
        for index, entry in enumerate(cli):
            if not isinstance(entry, dict) or not _non_empty(entry.get("command")):
                errors.append(f"{label} cli[{index}]: 缺少 command")
                continue
            _validate_entry(root, entry, f"{label} cli[{index}]", errors)

    _validate_contract(cap.get("contract"), label, errors)
    permissions = cap.get("permissions")
    _validate_permissions(permissions, label, errors)
    _validate_events(cap.get("operation_events"), label, errors)

    for key in ("diagnostics", "examples"):
        values = cap.get(key)
        if (
            not isinstance(values, list)
            or not values
            or not all(_non_empty(item) for item in values)
        ):
            errors.append(f"{label}: {key} 须为非空字符串列表")

    tests = cap.get("tests")
    if not isinstance(tests, list) or not tests:
        errors.append(f"{label}: tests 须为非空映射列表")
    else:
        for index, test in enumerate(tests):
            _validate_test(root, test, f"{label} tests[{index}]", errors)

    mcp = cap.get("mcp")
    if not isinstance(mcp, dict):
        errors.append(f"{label}: mcp 必须是对象")
        return
    status = mcp.get("status")
    if not isinstance(status, str) or status not in MCP_STATUSES:
        errors.append(f"{label}: mcp.status 无效 {status!r}")
        return
    tool = mcp.get("tool")
    if status == "implemented":
        if not isinstance(tool, str) or not TOOL_PATTERN.fullmatch(tool):
            errors.append(f"{label}: 已实现 MCP 工具名无效 {tool!r}")
            return
        events = cap.get("operation_events")
        if isinstance(events, dict) and events.get("status") == "gap":
            errors.append(f"{label}: 已实现 MCP 工具缺少操作事件")
        if not isinstance(human, list) or not human:
            errors.append(f"{label}: 已实现 MCP 工具必须有对应人工入口")
        if tool in FIRST_TOOLS:
            expected_entry = _resolve(root, FIRST_TOOL_HUMAN_ENTRY)
            mapped = isinstance(human, list) and any(
                isinstance(entry, dict)
                and entry.get("kind") == "desktop-source"
                and entry.get("symbol") == FIRST_TOOL_HUMAN_SYMBOL
                and _resolve(root, entry.get("entry")) == expected_entry
                for entry in human
            )
            if not mapped:
                errors.append(
                    f"{label}: 首批工具 {tool} 必须映射人工入口 desktop-source "
                    f"{FIRST_TOOL_HUMAN_SYMBOL}（{FIRST_TOOL_HUMAN_ENTRY}）"
                )
        if tool in declared_tools:
            errors.append(
                f"{label}: MCP 工具 {tool} 已登记到能力 {declared_tools[tool]['id']}"
            )
        contract = mcp.get("contract")
        if not isinstance(contract, dict):
            errors.append(f"{label}: mcp.contract 必须是对象")
            return
        schema = contract.get("input_schema")
        _validate_special_schema(tool, schema, f"{label} 工具 {tool}", errors)
        if contract.get("result_type") != "text":
            errors.append(f"{label}: MCP 工具 {tool} 结果类型必须为 text")
        if not isinstance(contract.get("scalar_only"), bool):
            errors.append(f"{label}: mcp.contract.scalar_only 必须是布尔值")
        tool_errors = contract.get("errors")
        if (
            not isinstance(tool_errors, list)
            or not tool_errors
            or not all(_non_empty(item) for item in tool_errors)
        ):
            errors.append(f"{label}: mcp.contract.errors 须为非空字符串列表")
        if isinstance(permissions, dict):
            if tool == "session_status" and permissions.get("human_confirmation") is not True:
                errors.append(f"{label}: session_status 必须要求人工确认")
            if tool in ("calibration_write", "calibration_batch_write"):
                if tool == "calibration_write" and contract.get("scalar_only") is not True:
                    errors.append(f"{label}: calibration_write 必须声明 scalar_only=true")
                if permissions.get("human_confirmation") is not True:
                    errors.append(f"{label}: {tool} 必须要求人工确认")
                if permissions.get("write_lease") is not True:
                    errors.append(f"{label}: {tool} 必须申请写权租约")
        declared_tools[tool] = {
            "id": cap_id,
            "schema": schema,
            "label": label,
        }
    else:
        if tool is not None:
            errors.append(f"{label}: 非 implemented 能力不得声明 MCP 工具名")
        owner = mcp.get("owner")
        if not _non_empty(owner):
            errors.append(f"{label}: mcp.owner 不能为空")
        reason = mcp.get("reason")
        if not _non_empty(reason):
            errors.append(f"{label}: mcp.reason 不能为空")
        if status == "gap":
            errors.append(f"{label}: 不允许新增未豁免 MCP 缺口")
        if status == "gap" and mcp.get("gap") != "P10.14":
            errors.append(f"{label}: MCP 缺口必须登记为 P10.14")
        if status == "exempt":
            if mcp.get("exemption") != "pure_visual":
                errors.append(f"{label}: MCP 豁免类型必须为 pure_visual")
            if not _non_empty(reason) or len(reason.strip()) < 8:
                errors.append(f"{label}: 纯视觉豁免必须逐项写明理由")
            if mcp.get("gap") is not None:
                errors.append(f"{label}: 豁免能力不得再登记 MCP 缺口")
            if isinstance(permissions, dict):
                for key in ("interaction_lease", "write_lease"):
                    if permissions.get(key) is True:
                        errors.append(f"{label}: 纯视觉豁免不得申请 {key}")


def _parse_tools(tools, errors, label="tools/list"):
    if not isinstance(tools, list):
        if label == "tools/list":
            errors.append("tools/list 结果缺少 tools 列表")
        else:
            errors.append(f"{label} 缺少工具列表")
        return {}
    actual = {}
    for index, tool in enumerate(tools):
        if not isinstance(tool, dict):
            errors.append(f"{label}[{index}] 必须是对象")
            continue
        name = tool.get("name")
        schema = tool.get("inputSchema")
        if not isinstance(name, str) or not TOOL_PATTERN.fullmatch(name):
            errors.append(f"{label}[{index}] 工具名无效 {name!r}")
            continue
        if name in actual:
            errors.append(f"{label} 工具重复: {name}")
            continue
        if not isinstance(schema, dict):
            errors.append(f"{label} 工具 {name} 缺少 inputSchema 对象")
            continue
        actual[name] = schema
    return actual


def _check_registry_capability_policy(registry, capabilities, errors):
    assisted = set(registry.get("assisted_tools", []))
    action_capabilities = registry.get("action_capabilities")
    if not isinstance(action_capabilities, dict):
        errors.append("协作注册表缺少稳定能力 ID 映射")
        action_capabilities = {}
    declared = {}
    for cap in capabilities:
        if not isinstance(cap, dict):
            continue
        mcp = cap.get("mcp")
        if (
            isinstance(mcp, dict)
            and mcp.get("status") == "implemented"
            and isinstance(mcp.get("tool"), str)
        ):
            declared[mcp["tool"]] = cap
    for tool in sorted(assisted - set(action_capabilities)):
        errors.append(f"协作动作 {tool} 缺少稳定能力 ID 映射")
    for tool in sorted(set(action_capabilities) - assisted):
        errors.append(f"协作动作 {tool} 未在协作 MCP 注册表登记")
    for tool, mapped in sorted(action_capabilities.items()):
        cap = declared.get(tool)
        if cap is None:
            errors.append(
                f"协作动作 {tool} 的稳定能力 ID 未对应能力清单中的已实现 MCP 工具"
            )
            continue
        expected = cap.get("id")
        if mapped != expected:
            errors.append(
                f"协作动作 {tool} 的稳定能力 ID {mapped!r} 与能力清单 {expected!r} 不一致"
            )
    for cap in capabilities:
        if not isinstance(cap, dict):
            continue
        mcp = cap.get("mcp")
        if not isinstance(mcp, dict) or mcp.get("status") != "implemented":
            continue
        tool = mcp.get("tool")
        if tool not in assisted:
            continue
        cap_id = cap.get("id", repr(cap.get("id")))
        permissions = cap.get("permissions")
        if not isinstance(permissions, dict) or permissions.get("human_confirmation") is not True:
            errors.append(f"能力 {cap_id}: 桌面协作 MCP 工具 {tool} 必须要求人工确认")
        human = cap.get("human")
        if not isinstance(human, list) or not any(
            isinstance(entry, dict)
            and isinstance(entry.get("kind"), str)
            and entry.get("kind") in ASSISTED_HUMAN_KINDS
            for entry in human
        ):
            errors.append(
                f"能力 {cap_id}: 桌面协作 MCP 工具 {tool} 必须映射桌面人工入口"
            )


def check(root, data, tools, registry=None):
    root = Path(root)
    errors = []
    if not isinstance(data, dict):
        return ["能力清单顶层必须是 JSON 对象"]
    version = data.get("schema_version")
    if isinstance(version, bool) or version != 1:
        errors.append("schema_version 必须为整数 1")
    capabilities = data.get("capabilities")
    if not isinstance(capabilities, list) or not capabilities:
        errors.append("capabilities 必须是非空列表")
        capabilities = []
    if len(capabilities) < MIN_CAPABILITIES:
        errors.append(
            f"能力覆盖低于已验基线 {MIN_CAPABILITIES}: 当前 {len(capabilities)}"
        )
    implemented_count = sum(
        isinstance(cap, dict)
        and isinstance(cap.get("mcp"), dict)
        and cap["mcp"].get("status") == "implemented"
        for cap in capabilities
    )
    exempt_count = sum(
        isinstance(cap, dict)
        and isinstance(cap.get("mcp"), dict)
        and cap["mcp"].get("status") == "exempt"
        for cap in capabilities
    )
    if implemented_count < MIN_IMPLEMENTED_TOOLS:
        errors.append(
            f"已实现 MCP 工具低于已验基线 {MIN_IMPLEMENTED_TOOLS}: 当前 {implemented_count}"
        )
    if exempt_count > MAX_EXEMPT_CAPABILITIES:
        errors.append(
            f"纯视觉豁免超过上限 {MAX_EXEMPT_CAPABILITIES}: 当前 {exempt_count}"
        )
    partial_event_count = sum(
        isinstance(cap, dict)
        and isinstance(cap.get("operation_events"), dict)
        and cap["operation_events"].get("status") in ("partial", "present")
        for cap in capabilities
    )
    if partial_event_count < MIN_PARTIAL_EVENT_CHAINS:
        errors.append(
            "operation_events.partial 低于已验基线 "
            f"{MIN_PARTIAL_EVENT_CHAINS}: 当前 {partial_event_count}"
        )

    seen_ids = set()
    declared_tools = {}
    for cap in capabilities:
        _validate_capability(root, cap, seen_ids, declared_tools, errors)

    _validate_shared_event_chain(root, errors)
    _check_event_routes(root, capabilities, errors)

    actual_tools = _parse_tools(tools, errors)
    for tool, meta in declared_tools.items():
        if tool not in actual_tools:
            errors.append(
                f"能力 {meta['id']} 声明的 MCP 工具 {tool} 未出现在 tools/list"
            )
            continue
        if _canonical(meta["schema"]) != _canonical(actual_tools[tool]):
            errors.append(
                f"能力 {meta['id']} 的 MCP 工具 {tool} 契约与 tools/list 不一致"
            )
    for tool in actual_tools:
        if tool not in declared_tools:
            errors.append(f"tools/list 工具 {tool} 未在能力清单登记")

    registry_loaded = registry is not None
    if registry is None:
        try:
            registry = load_registry(root)
            registry_loaded = True
        except (OSError, UnicodeError, ValueError) as exc:
            errors.append(f"业务注册表无法读取: {exc}")
            registry = {}
    if registry_loaded:
        registered_tools = _parse_tools(
            registry.get("tools"),
            errors,
            label="业务注册表",
        )
        for tool, meta in declared_tools.items():
            if tool not in registered_tools:
                errors.append(
                    f"能力 {meta['id']} 声明的 MCP 工具 {tool} 未出现在业务注册表"
                )
                continue
            if _canonical(meta["schema"]) != _canonical(registered_tools[tool]):
                errors.append(
                    f"能力 {meta['id']} 的 MCP 工具 {tool} 契约与业务注册表不一致"
                )
        for tool in registered_tools:
            if tool not in declared_tools:
                errors.append(f"业务注册表工具 {tool} 未在能力清单登记")
        for tool, schema in registered_tools.items():
            if tool not in actual_tools:
                errors.append(
                    f"业务注册表声明的 MCP 工具 {tool} 未出现在 tools/list"
                )
                continue
            if _canonical(schema) != _canonical(actual_tools[tool]):
                errors.append(
                    f"MCP 工具 {tool} 的业务注册表契约与 tools/list 不一致"
                )
        assisted = set(registry.get("assisted_tools", []))
        actions = set(registry.get("action_tools", []))
        for tool in sorted(assisted - actions):
            errors.append(f"业务协议 AssistedAction 缺少 MCP 协作动作 {tool}")
        for tool in sorted(actions - assisted):
            errors.append(f"业务协议动作 {tool} 未在协作 MCP 注册表登记")
        dispatched = set(registry.get("dispatched", []))
        for tool in sorted(registered_tools):
            if tool not in dispatched:
                errors.append(f"业务注册表工具 {tool} 在 call_tool 中没有分发")
        for tool in sorted(dispatched - set(registered_tools)):
            errors.append(f"call_tool 分发工具 {tool} 未在业务注册表登记")
        _check_registry_capability_policy(registry, capabilities, errors)

    for tool in FIRST_TOOLS:
        if tool not in actual_tools:
            errors.append(f"tools/list 缺少首批 MCP 工具 {tool}")
        else:
            _validate_special_schema(
                tool,
                actual_tools[tool],
                f"tools/list 工具 {tool}",
                errors,
            )

    unique = []
    for error in errors:
        if error not in unique:
            unique.append(error)
    return unique


def _extract_tools(payload):
    if isinstance(payload, list):
        if payload and all(isinstance(item, dict) and "result" in item for item in payload):
            for item in payload:
                result = item.get("result")
                if isinstance(result, dict) and isinstance(result.get("tools"), list):
                    return result["tools"]
            raise ValueError("JSON-RPC 输出中没有 tools 列表")
        return payload
    if isinstance(payload, dict):
        result = payload.get("result")
        if isinstance(result, dict) and isinstance(result.get("tools"), list):
            return result["tools"]
        if isinstance(payload.get("tools"), list):
            return payload["tools"]
    raise ValueError("无法从 JSON 中提取 tools 列表")


def load_tools_json(path):
    return _extract_tools(json.loads(Path(path).read_text(encoding="utf-8")))


def _verify_local_event_log(responses):
    """核对同一进程的实际回执与日志，不将会话日志当作跨入口对账。"""
    by_id = {}
    for response in responses:
        if not isinstance(response, dict) or type(response.get("id")) is not int:
            raise ValueError("MCP 回执缺少整数请求 ID")
        if response["id"] in by_id:
            raise ValueError("MCP 回执重复")
        by_id[response["id"]] = response.get("result")
    expected = []
    for index, tool in enumerate(LOCAL_EVENT_TOOLS, 3):
        result = by_id.get(index)
        # 这三项需要脚本输入，空参数必须拒绝。其余四项仅查询本地信息。
        rejected = tool in ("script_check", "script_verify", "script_probe")
        if not isinstance(result, dict) or result.get("isError") is not rejected:
            raise ValueError(f"{tool} 空参数调用回执不符")
        expected.append(f"- tools/call：{'error' if rejected else 'ok'} {tool}")
    try:
        log = by_id[3 + len(LOCAL_EVENT_TOOLS)]["contents"][0]["text"]
    except (KeyError, TypeError, IndexError) as exc:
        raise ValueError("MCP 会话日志资源不可读") from exc
    if not isinstance(log, str) or [line for line in log.splitlines()
                                    if line.startswith("- tools/call")] != expected:
        raise ValueError("本地 MCP 工具事件缺失、乱序或结果与回执不一致")


def load_tools_from_openape(binary):
    requests = "\n".join([
        json.dumps({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "check-capabilities", "version": "1"},
            },
        }),
        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        # 仅允许固定的本地无写入工具，不执行清单或 tools/list 传入的任意工具。
        *(json.dumps({"jsonrpc": "2.0", "id": index, "method": "tools/call",
                      "params": {"name": tool, "arguments": {}}})
          for index, tool in enumerate(LOCAL_EVENT_TOOLS, 3)),
        json.dumps({"jsonrpc": "2.0", "id": 3 + len(LOCAL_EVENT_TOOLS),
                    "method": "resources/read", "params": {"uri": "openape://logs/session"}}),
    ]) + "\n"
    try:
        completed = subprocess.run(
            [str(binary), "mcp"],
            input=requests,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise ValueError(f"无法运行 {binary} mcp: {exc}") from exc
    if completed.returncode != 0:
        detail = completed.stderr.strip() or f"退出码 {completed.returncode}"
        raise ValueError(f"{binary} mcp 失败: {detail}")
    responses = []
    for line in completed.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ValueError(f"{binary} mcp 输出非 JSON: {exc}") from exc
        responses.append(item)
    _verify_local_event_log(responses)
    for item in responses:
        if item.get("id") == 2 and isinstance(item.get("result"), dict):
            tools = item["result"].get("tools")
            if isinstance(tools, list):
                return tools
    raise ValueError(f"{binary} mcp 未返回 tools/list 响应")


def _default_binary(root):
    for name in ("target/debug/openape", "target/release/openape"):
        candidate = root / name
        if candidate.is_file():
            return candidate
        windows = candidate.with_suffix(".exe")
        if windows.is_file():
            return windows
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=(
            "校验业务协议、源码注册表、MCP tools/list、能力清单、"
            "人工入口与测试映射"
        )
    )
    parser.add_argument("--root", default=str(ROOT), help="仓库根目录")
    parser.add_argument(
        "--capabilities",
        default=str(CAPABILITIES),
        help="能力清单路径（相对仓库根或绝对路径）",
    )
    parser.add_argument("--openape", help="openape 可执行文件，运行 mcp 获取 tools/list 并核对本地只读工具日志")
    parser.add_argument("--tools-json", help="预采集的 tools/list JSON 文件")
    parser.add_argument("--require-complete-events", action="store_true",
                        help="逐项列出未完成的非豁免操作事件并阻止 P10.14 放行")
    args = parser.parse_args(argv)

    root = Path(args.root).resolve()
    capabilities_path = Path(args.capabilities)
    if not capabilities_path.is_absolute():
        capabilities_path = root / capabilities_path
    try:
        data = json.loads(capabilities_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        print(f"ERROR: 读取能力清单失败: {exc}", file=sys.stderr)
        return 2

    try:
        if args.tools_json:
            tools = load_tools_json(args.tools_json)
        else:
            binary = Path(args.openape) if args.openape else _default_binary(root)
            if binary is None:
                print(
                    "ERROR: 需要 --openape 或 --tools-json，或先构建 target/debug/openape",
                    file=sys.stderr,
                )
                return 2
            tools = load_tools_from_openape(binary)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    errors = check(root, data, tools)
    for error in errors:
        print(f"VIOLATION: {error}")
    if errors:
        print(f"FAIL: {len(errors)} capability violation(s)")
        return 1
    pending = [cap for cap in data["capabilities"] if cap["mcp"]["status"] != "exempt"
               and cap["operation_events"]["status"] != "present"]
    if pending:
        print(f"PENDING: {len(pending)} capabilities lack human/MCP event reconciliation")
        for route in ("desktop_query", "desktop_approval", "session_log", None):
            ids = [cap["id"] for cap in pending if cap["operation_events"].get("route") == route]
            if ids:
                print(f"  {route or 'gap'} ({len(ids)}): {', '.join(ids)}")
        if args.require_complete_events:
            return 1
    if args.require_complete_events:
        if args.tools_json:
            print("FAIL: 事件对账必须提供实际 CLI")
            return 1
        try:
            _run_event_tests(root, binary)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            print(f"FAIL: {exc}")
            return 1
    implemented = sorted(
        cap["mcp"]["tool"]
        for cap in data["capabilities"]
        if cap.get("mcp", {}).get("status") == "implemented"
    )
    print(
        f"OK: {len(data['capabilities'])} capabilities, "
        f"{len(implemented)} MCP tools verified"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
