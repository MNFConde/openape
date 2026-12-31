"""check-capabilities.py 的纯标准库正例与负例测试。"""

import copy
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CAPABILITIES = ROOT / "script" / "capabilities.json"

SPEC = importlib.util.spec_from_file_location(
    "check_capabilities", Path(__file__).with_name("check-capabilities.py")
)
checker = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = checker
SPEC.loader.exec_module(checker)


def load_data():
    return json.loads(CAPABILITIES.read_text(encoding="utf-8"))


def tools_for(data):
    return [
        {
            "name": cap["mcp"]["tool"],
            "inputSchema": copy.deepcopy(cap["mcp"]["contract"]["input_schema"]),
        }
        for cap in data["capabilities"]
        if cap.get("mcp", {}).get("status") == "implemented"
    ]


def registry_for():
    return copy.deepcopy(checker.load_registry(ROOT))


def by_id(data, cap_id):
    for cap in data["capabilities"]:
        if cap.get("id") == cap_id:
            return cap
    raise AssertionError(f"缺少能力 {cap_id}")


class CapabilityGateTests(unittest.TestCase):
    def setUp(self):
        self.data = load_data()
        self.tools = tools_for(self.data)

    def assertViolation(self, needle, data=None, tools=None, registry=None):
        errors = checker.check(
            ROOT,
            self.data if data is None else data,
            self.tools if tools is None else tools,
            registry=registry,
        )
        self.assertTrue(errors, f"期望违规包含 {needle!r}")
        self.assertTrue(
            any(needle in error for error in errors),
            f"缺少 {needle!r}；实际：{errors}",
        )

    def test_current_capabilities_pass_positive(self):
        self.assertEqual(checker.check(ROOT, self.data, self.tools), [])
        names = {tool["name"] for tool in self.tools}
        self.assertTrue({"session_status", "calibration_write"} <= names)
        for cap in self.data["capabilities"]:
            mcp = cap["mcp"]
            if mcp["status"] == "gap":
                self.assertEqual(mcp.get("gap"), "P10.14", cap["id"])
            elif mcp["status"] == "exempt":
                self.assertEqual(mcp.get("exemption"), "pure_visual", cap["id"])
                self.assertTrue(mcp.get("reason", "").strip(), cap["id"])

    def test_coverage_baselines_reject_tool_removal_and_event_regression(self):
        data = copy.deepcopy(self.data)
        for cap in data["capabilities"]:
            if cap.get("mcp", {}).get("status") == "implemented":
                cap["mcp"]["status"] = "gap"
                cap["mcp"].pop("tool", None)
        errors = checker.check(ROOT, data, [], registry=registry_for())
        self.assertTrue(any("已实现 MCP 工具低于已验基线" in item for item in errors), errors)

        data = copy.deepcopy(self.data)
        partial = next(
            cap for cap in data["capabilities"]
            if cap["operation_events"]["status"] == "present"
        )
        partial["operation_events"].update(
            status="gap", gap="P10.14", owner="P10.14", note="测试回退"
        )
        self.assertViolation("operation_events.partial 低于已验基线", data=data)

    def test_shared_event_chain_requires_real_ui_calls_and_business_mapping(self):
        self.assertEqual(
            checker._shared_event_chain(ROOT),
            {
                "ui_calls": {
                    "propose": True,
                    "begin_step": True,
                    "takeover": True,
                    "confirm": True,
                    "reject": True,
                    "finish_step": True,
                    "disconnect": True,
                },
                "audit_mapping": {
                    "propose": "intent_shown",
                    "begin_step": "step_started",
                    "takeover": "taken_over",
                    "confirm": "confirmed",
                    "reject": "denied",
                    "finish_step": "step_finished",
                    "disconnect": "disconnected",
                },
            },
        )

        ui_rel = checker.SHARED_UI_REGISTRY
        capture_rel = checker.HISTORY_REGISTRY
        history_rel = Path("crates/desktop-source/src/history.rs")
        capture = (ROOT / capture_rel).read_text(encoding="utf-8")
        ui_source = (ROOT / ui_rel).read_text(encoding="utf-8")
        history_source = (ROOT / history_rel).read_text(encoding="utf-8")
        (ROOT / "tmp").mkdir(exist_ok=True)
        cases = (
            ("capture", "action_name(entry.action)", "other(entry.action)"),
            ("capture", "source_name(entry.actor.source)", "other(entry.actor.source)"),
            ("history", 'Source::Ai => "ai"', 'Source::Ai => "human"'),
            ("ui", "safety.takeover(", "safety.other("),
            ("history", 'AuditAction::IntentShown => "intent_shown"', 'AuditAction::IntentShown => "other"'),
            ("history", 'AuditAction::StepStarted => "step_started"', 'AuditAction::StepStarted => "other"'),
            ("history", 'AuditAction::TakenOver => "taken_over"', 'AuditAction::TakenOver => "other"'),
            ("ui", "safety.confirm(", "safety.confirmed("),
            ("ui", "safety.reject(", "safety.rejected("),
            ("ui", "safety.finish_step(", "safety.finish("),
            ("ui", "safety.disconnect(", "safety.close("),
            ("history", "AuditAction::Confirmed => \"confirmed\"", "AuditAction::Confirmed => \"other\""),
            ("history", "AuditAction::Denied => \"denied\"", "AuditAction::Denied => \"other\""),
            ("history", "AuditAction::StepFinished => \"step_finished\"", "AuditAction::StepFinished => \"other\""),
            ("history", "AuditAction::Disconnected => \"disconnected\"", "AuditAction::Disconnected => \"other\""),
        )
        for source_kind, original, replacement in cases:
            with self.subTest(source_kind=source_kind, original=original):
                with tempfile.TemporaryDirectory(
                    dir=ROOT / "tmp", prefix="check-shared-events-"
                ) as temp:
                    fixture = Path(temp)
                    (fixture / ui_rel).parent.mkdir(parents=True, exist_ok=True)
                    (fixture / history_rel).parent.mkdir(parents=True, exist_ok=True)
                    (fixture / ui_rel).write_text(
                        ui_source.replace(original, replacement)
                        if source_kind == "ui" else ui_source,
                        encoding="utf-8",
                    )
                    (fixture / capture_rel).write_text(
                        capture.replace(original, replacement) if source_kind == "capture" else capture,
                        encoding="utf-8",
                    )
                    (fixture / history_rel).write_text(
                        history_source.replace(original, replacement)
                        if source_kind == "history" else history_source,
                        encoding="utf-8",
                    )
                    errors = []
                    checker._validate_shared_event_chain(fixture, errors)
                    self.assertTrue(errors, "伪造或移除事件结构必须被拒绝")

    def test_protocol_cli_and_runtime_registries_match_capabilities(self):
        registry = registry_for()
        self.assertEqual(
            {tool["name"] for tool in registry["tools"]},
            {tool["name"] for tool in self.tools},
        )
        self.assertEqual(
            set(registry["assisted_tools"]),
            set(registry["action_tools"]),
        )
        self.assertEqual(
            set(registry["action_capabilities"]),
            set(registry["assisted_tools"]),
        )
        self.assertEqual(
            registry["action_capabilities"]["workbench_pages"],
            "workbench.pages",
        )
        self.assertEqual(
            {tool["name"] for tool in self.tools},
            set(registry["dispatched"]),
        )
        self.assertEqual(
            checker.check(ROOT, self.data, self.tools, registry=registry),
            [],
        )

    def test_registry_drift_is_rejected(self):
        registry = registry_for()
        registry["tools"] = [
            tool
            for tool in registry["tools"]
            if tool["name"] != "calibration_write"
        ]
        self.assertViolation(
            "声明的 MCP 工具 calibration_write 未出现在业务注册表",
            registry=registry,
        )

        registry = registry_for()
        registry["tools"].append(
            {
                "name": "rogue_tool",
                "inputSchema": {"type": "object", "properties": {}},
            }
        )
        self.assertViolation(
            "业务注册表工具 rogue_tool 未在能力清单登记",
            registry=registry,
        )

        registry = registry_for()
        for tool in registry["tools"]:
            if tool["name"] == "session_status":
                tool["inputSchema"]["properties"]["extra"] = {"type": "string"}
        self.assertViolation(
            "契约与业务注册表不一致",
            registry=registry,
        )
        self.assertViolation(
            "业务注册表契约与 tools/list 不一致",
            registry=registry,
        )

        registry = registry_for()
        registry["dispatched"].remove("workbench_group")
        self.assertViolation(
            "业务注册表工具 workbench_group 在 call_tool 中没有分发",
            registry=registry,
        )

        registry = registry_for()
        registry["dispatched"].add("ghost_tool")
        self.assertViolation(
            "call_tool 分发工具 ghost_tool 未在业务注册表登记",
            registry=registry,
        )

        registry = registry_for()
        registry["action_tools"].remove("replay_report")
        self.assertViolation(
            "业务协议 AssistedAction 缺少 MCP 协作动作 replay_report",
            registry=registry,
        )

        registry = registry_for()
        registry["assisted_tools"].remove("workbench_group")
        self.assertViolation(
            "业务协议动作 workbench_group 未在协作 MCP 注册表登记",
            registry=registry,
        )

        registry = registry_for()
        registry["action_capabilities"]["workbench_pages"] = "workbench.selection"
        self.assertViolation(
            "协作动作 workbench_pages 的稳定能力 ID",
            registry=registry,
        )

        registry = registry_for()
        registry["action_capabilities"].pop("workbench_pages")
        self.assertViolation(
            "协作动作 workbench_pages 缺少稳定能力 ID 映射",
            registry=registry,
        )

    def test_dispatch_only_accepts_literal_match_name_arms(self):
        body = r"""
            let decoy = "calibration_write";
            let _ = "script_check";
            match name {
                "first" => { match other { "nested" => Ok(decoy), _ => Err(decoy) } }
                "second" => { Ok(decoy) },
                "session_status" | "workbench_group" => Ok(decoy),
                other if other == "marker_preview" => Err("replay_report"),
                other => Err(format!("project_publish {other}")),
            }
        """
        self.assertEqual(
            checker._match_name_dispatch_names(body),
            {"first", "second", "session_status", "workbench_group"},
        )

    def test_capability_mapping_requires_explicit_match_arms(self):
        read_source = r"""
            fn capability(self) -> &'static str {
                let decoy = "wrong.id";
                match self {
                    Self::First => "session.report",
                    Self::Second => "diagnostics.faults",
                }
            }
        """
        read_map = checker._read_kind_capability_map(read_source)
        self.assertEqual(
            read_map,
            {"First": "session.report", "Second": "diagnostics.faults"},
        )

        action_source = r"""
            fn capability(&self) -> &'static str {
                let decoy = "wrong.id";
                match self.action {
                    AssistedAction::Literal { .. } => "workbench.pages",
                    AssistedAction::Helper {} => {
                        crate::assist_read::ReadKind::First.capability()
                    },
                }
            }
        """
        self.assertEqual(
            checker._action_capability_map(action_source, read_map),
            {"Literal": "workbench.pages", "Helper": "session.report"},
        )

        malformed = """
            fn capability(&self) -> &'static str {
                match self.action {
                    _ => "workbench.pages",
                }
            }
        """
        with self.assertRaises(ValueError):
            checker._action_capability_map(malformed, read_map)

    def test_desktop_mcp_requires_confirmation_and_desktop_entry(self):
        data = copy.deepcopy(self.data)
        by_id(data, "workbench.group")["permissions"]["human_confirmation"] = False
        self.assertViolation(
            "桌面协作 MCP 工具 workbench_group 必须要求人工确认",
            data=data,
        )

        data = copy.deepcopy(self.data)
        workbench = by_id(data, "workbench.group")
        workbench["human"] = [
            entry for entry in workbench["human"] if entry["kind"] == "library"
        ]
        self.assertViolation(
            "桌面协作 MCP 工具 workbench_group 必须映射桌面人工入口",
            data=data,
        )

    def test_batch_write_requires_both_approval_and_lease(self):
        for key, reason in (("human_confirmation", "要求人工确认"), ("write_lease", "申请写权租约")):
            data = copy.deepcopy(self.data)
            by_id(data, "calibration.batch_write")["permissions"][key] = False
            self.assertViolation(f"calibration_batch_write 必须{reason}", data=data)

    def test_first_tools_contract_and_human_entry(self):
        status = by_id(self.data, "session.status")
        write = by_id(self.data, "calibration.scalar_write")
        self.assertEqual(status["mcp"]["tool"], "session_status")
        self.assertEqual(write["mcp"]["tool"], "calibration_write")
        self.assertEqual(
            status["mcp"]["contract"]["input_schema"],
            {"type": "object", "properties": {}, "additionalProperties": False},
        )
        self.assertEqual(
            write["mcp"]["contract"]["input_schema"],
            {
                "type": "object",
                "properties": {
                    "symbol": {"type": "string"},
                    "expected": {"type": "number"},
                    "value": {"type": "number"},
                },
                "required": ["symbol", "expected", "value"],
                "additionalProperties": False,
            },
        )
        for cap in (status, write):
            self.assertEqual(cap["mcp"]["contract"]["result_type"], "text")
            self.assertTrue(cap["permissions"]["human_confirmation"], cap["id"])
            self.assertTrue(
                any(
                    entry["kind"] == "desktop-source"
                    and entry["entry"] == checker.FIRST_TOOL_HUMAN_ENTRY
                    and entry["symbol"] == checker.FIRST_TOOL_HUMAN_SYMBOL
                    for entry in cap["human"]
                ),
                cap["id"],
            )
        self.assertTrue(write["mcp"]["contract"]["scalar_only"])
        self.assertTrue(write["permissions"]["write_lease"])

    def test_extract_tools_accepts_known_shapes_and_rejects_others(self):
        tools = [{"name": "demo", "inputSchema": {"type": "object"}}]
        for payload in (
            tools,
            {"tools": tools},
            {"result": {"tools": tools}},
            [{"jsonrpc": "2.0", "id": 1, "result": {"tools": tools}}],
        ):
            self.assertEqual(checker._extract_tools(payload), tools)
        for payload in (None, "text", {}, {"result": {}}, [{"result": {}}]):
            with self.assertRaises(ValueError):
                checker._extract_tools(payload)

    def test_missing_and_extra_tools_are_rejected(self):
        missing = [tool for tool in self.tools if tool["name"] != "calibration_write"]
        self.assertViolation(
            "声明的 MCP 工具 calibration_write 未出现在 tools/list", tools=missing
        )
        extra = self.tools + [
            {"name": "rogue_tool", "inputSchema": {"type": "object", "properties": {}}}
        ]
        self.assertViolation(
            "tools/list 工具 rogue_tool 未在能力清单登记", tools=extra
        )
        no_first = [
            tool for tool in self.tools if tool["name"] not in checker.FIRST_TOOLS
        ]
        self.assertViolation(
            "tools/list 缺少首批 MCP 工具 session_status", tools=no_first
        )

    def test_tools_list_schema_drift_is_rejected(self):
        drifted = copy.deepcopy(self.tools)
        for tool in drifted:
            if tool["name"] == "calibration_write":
                tool["inputSchema"]["properties"]["symbol"]["type"] = "integer"
        self.assertViolation("契约与 tools/list 不一致", tools=drifted)

    def test_session_status_and_calibration_write_schema_breaks(self):
        cases = (
            (
                "session.status",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "properties", {"extra": {"type": "string"}}
                ),
                "session_status 必须无参数",
            ),
            (
                "session.status",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "additionalProperties", True
                ),
                "session_status 必须禁用额外参数",
            ),
            (
                "session.status",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "required", ["extra"]
                ),
                "session_status 不得声明必需参数",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "required", ["symbol", "expected"]
                ),
                "calibration_write 必须且只能要求 symbol/expected/value 三个参数",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["mcp"]["contract"]["input_schema"]["properties"][
                    "symbol"
                ].__setitem__("type", "integer"),
                "calibration_write 参数须恰为 symbol:string/expected:number/value:number",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "additionalProperties", True
                ),
                "calibration_write 必须禁用额外参数",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["mcp"]["contract"].__setitem__("scalar_only", False),
                "calibration_write 必须声明 scalar_only=true",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["mcp"]["contract"].__setitem__("result_type", "json"),
                "结果类型必须为 text",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["permissions"].__setitem__("write_lease", False),
                "calibration_write 必须申请写权租约",
            ),
            (
                "calibration.scalar_write",
                lambda cap: cap["permissions"].__setitem__(
                    "human_confirmation", False
                ),
                "calibration_write 必须要求人工确认",
            ),
            (
                "session.status",
                lambda cap: cap["permissions"].__setitem__(
                    "human_confirmation", False
                ),
                "session_status 必须要求人工确认",
            ),
        )
        for cap_id, mutate, needle in cases:
            with self.subTest(needle=needle):
                data = copy.deepcopy(self.data)
                mutate(by_id(data, cap_id))
                self.assertViolation(needle, data=data, tools=tools_for(data))

    def test_first_tools_must_keep_desktop_editor_entry(self):
        data = copy.deepcopy(self.data)
        write = by_id(data, "calibration.scalar_write")
        write["human"] = [
            entry for entry in write["human"] if entry["symbol"] != "Editor::run"
        ]
        self.assertViolation(
            "首批工具 calibration_write 必须映射人工入口 desktop-source Editor::run",
            data=data,
        )

    def test_implemented_tools_require_a_human_entry(self):
        data = copy.deepcopy(self.data)
        status = by_id(data, "session.status")
        status["human"] = []
        status["human_gap"] = "P10.14"
        status["human_note"] = "测试缺口说明"
        self.assertViolation("已实现 MCP 工具必须有对应人工入口", data=data)

    def test_missing_or_broken_human_and_test_mappings(self):
        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["human"] = []
        self.assertViolation("缺少人工入口时必须登记 human_gap=P10.14", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["human"][0]["entry"] = "../outside.rs"
        self.assertViolation("入口文件不存在或越出仓库", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["human"][0]["symbol"] = "NoSuchSymbol"
        self.assertViolation("中找不到符号 NoSuchSymbol", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["tests"] = []
        self.assertViolation("tests 须为非空映射列表", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["tests"][0]["name"] = "no_such_test"
        self.assertViolation("找不到测试 no_such_test", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["tests"][0]["path"] = "../outside.rs"
        self.assertViolation("测试文件不存在或越出仓库", data=data)

    def test_malformed_human_entries_and_test_mappings_are_rejected(self):
        cases = (
            (
                lambda cap: cap.__setitem__("human", ["cli"]),
                "入口必须是对象",
            ),
            (
                lambda cap: cap["human"][0].__setitem__("kind", "web"),
                "未知入口类型 'web'",
            ),
            (
                lambda cap: cap["human"][0].__setitem__("symbol", "bad-symbol"),
                "符号格式无效",
            ),
            (
                lambda cap: cap["human"][0].pop("detail"),
                "缺少入口说明 detail",
            ),
            (
                lambda cap: cap.__setitem__("tests", ["cli"]),
                "测试映射必须是对象",
            ),
            (
                lambda cap: cap["tests"][0].__setitem__("name", "bad-name"),
                "测试名格式无效",
            ),
            (
                lambda cap: cap["tests"][0].__setitem__("path", ""),
                "测试文件不存在或越出仓库",
            ),
        )
        for mutate, needle in cases:
            with self.subTest(needle=needle):
                data = copy.deepcopy(self.data)
                mutate(by_id(data, "session.channels.list"))
                self.assertViolation(needle, data=data)

    def test_ignored_test_mapping_is_rejected(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(
            dir=ROOT / "tmp", prefix="check-capabilities-test-"
        ) as temp:
            mapped = Path(temp) / "mapped.rs"
            mapped.write_text(
                "#[test]\n#[ignore]\nfn skipped_mapping() {}\n",
                encoding="utf-8",
            )
            errors = []
            checker._validate_test(
                ROOT,
                {
                    "path": mapped.relative_to(ROOT.resolve()).as_posix(),
                    "name": "skipped_mapping",
                },
                "能力 demo",
                errors,
            )
            self.assertTrue(
                any("测试 skipped_mapping 被忽略" in error for error in errors),
                errors,
            )

    def test_symbols_and_tests_must_be_real_definitions(self):
        self.assertTrue(
            checker._symbol_present(
                "struct Foo {}\nimpl Foo { fn run(&self) {} }",
                "Foo::run",
            )
        )
        self.assertFalse(
            checker._symbol_present(
                "struct Foo {}\nimpl Bar { fn run(&self) {} }",
                "Foo::run",
            )
        )
        self.assertFalse(
            checker._symbol_present(
                '// impl Foo { fn run() {} }\nconst TEXT: &str = "fn run()";',
                "Foo::run",
            )
        )

        self.assertTrue(
            checker._test_present("#[test]\nfn real_test() {}", "real_test")
        )
        self.assertTrue(
            checker._test_present(
                '#[tokio::test(flavor = "multi_thread")]\nasync fn async_test() {}',
                "async_test",
            )
        )
        self.assertFalse(
            checker._test_present("fn helper() {}", "helper")
        )
        self.assertFalse(
            checker._test_present("#[cfg(test)]\nfn helper() {}", "helper")
        )
        self.assertFalse(
            checker._test_present(
                "#[test]\n#[ignore]\nfn skipped() {}", "skipped"
            )
        )
        self.assertFalse(
            checker._test_present(
                '#[test]\n#[cfg_attr(not(target_os = "linux"), ignore)]\n'
                "fn skipped() {}",
                "skipped",
            )
        )

    def test_operation_events_contract_and_diagnostics_must_be_complete(self):
        cases = (
            (
                "session.status",
                lambda cap: cap["operation_events"].update(status="partial", note=""),
                "operation_events.note 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].update(status="partial", owner=""),
                "operation_events.owner 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].update(status="partial", gap=""),
                "operation_events.gap 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].__setitem__("status", "unknown"),
                "operation_events.status 无效",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].__setitem__("current", " "),
                "operation_events.current 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("input", ""),
                "contract.input 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("errors", []),
                "contract.errors 须为非空字符串列表",
            ),
            (
                "session.channels.list",
                lambda cap: cap["permissions"].__setitem__("notes", ""),
                "permissions.notes 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["permissions"].__setitem__("write_lease", "no"),
                "permissions.write_lease 必须是布尔值",
            ),
            (
                "session.channels.list",
                lambda cap: cap.__setitem__("diagnostics", []),
                "diagnostics 须为非空字符串列表",
            ),
            (
                "session.channels.list",
                lambda cap: cap.__setitem__("examples", []),
                "examples 须为非空字符串列表",
            ),
        )
        for cap_id, mutate, needle in cases:
            with self.subTest(needle=needle):
                data = copy.deepcopy(self.data)
                mutate(by_id(data, cap_id))
                self.assertViolation(needle, data=data)

    def test_operation_visibility_missing_or_inconsistent_is_rejected(self):
        cases = (
            (
                lambda cap: cap.pop("operation_events"),
                "operation_events 必须是对象",
            ),
            (
                lambda cap: cap.__setitem__("operation_events", []),
                "operation_events 必须是对象",
            ),
            (
                lambda cap: cap["operation_events"].pop("status"),
                "operation_events.status 无效",
            ),
            (
                lambda cap: cap["operation_events"].pop("current"),
                "operation_events.current 不能为空",
            ),
            (
                lambda cap: cap["operation_events"].update(status="partial", owner="required", note="required"),
                "operation_events.gap 不能为空",
            ),
            (
                lambda cap: cap["operation_events"].update(status="partial", gap="required", note="required"),
                "operation_events.owner 不能为空",
            ),
            (
                lambda cap: cap["operation_events"].update(status="partial", owner="required", gap="required"),
                "operation_events.note 不能为空",
            ),
            (
                lambda cap: cap["operation_events"].update(gap="unexpected"),
                "operation_events.gap 在 present 状态必须为空",
            ),
        )
        for mutate, needle in cases:
            with self.subTest(needle=needle):
                data = copy.deepcopy(self.data)
                mutate(by_id(data, "workbench.group"))
                self.assertViolation(needle, data=data)

        data = copy.deepcopy(self.data)
        events = by_id(data, "workbench.group")["operation_events"]
        events["status"] = "present"
        events.pop("verified_by")
        events["note"] = "当前事件已接入"
        self.assertViolation("禁止标记 present", data=data)

    def test_mass_status_promotion_cannot_reuse_partial_evidence(self):
        data = copy.deepcopy(self.data)
        for cap in data["capabilities"]:
            if cap["mcp"]["status"] == "implemented":
                events = cap["operation_events"]
                events["status"] = "present"
                events.pop("verified_by")
        errors = checker.check(ROOT, data, self.tools)
        self.assertEqual(sum("禁止标记 present" in error for error in errors), 78)

    def test_operation_event_paths_cannot_be_swapped_or_borrowed(self):
        for cap_id, route in (("session.health", "desktop_approval"),
                              ("script.check", "desktop_query"),
                              ("workbench.group", "session_log")):
            with self.subTest(cap=cap_id):
                data = copy.deepcopy(self.data)
                by_id(data, cap_id)["operation_events"]["route"] = route
                self.assertViolation("操作事件路径与生产分发不一致", data=data)
        data = copy.deepcopy(self.data)
        by_id(data, "workbench.visual.hover")["operation_events"]["status"] = "partial"
        self.assertViolation("纯视觉豁免不得计入", data=data)
        data = copy.deepcopy(self.data)
        by_id(data, "session.health")["human"] = by_id(data, "workbench.group")["human"]
        self.assertViolation("缺少人工查询事件入口", data=data)

    def test_source_routes_reject_cross_wiring_and_comment_decoys(self):
        sources = [(ROOT / path).read_text(encoding="utf-8").split("#[cfg(test)]", 1)[0]
                   for path in (checker.SHARED_UI_REGISTRY, checker.HISTORY_REGISTRY,
                                checker.READ_KIND_REGISTRY, checker.SCRIPT_REGISTRY,
                                checker.MCP_LOG_REGISTRY)]
        routes = checker._event_routes(*sources)
        self.assertEqual(len(routes), 78)
        for index, old, new in (
            (0, "(ReadKind::SessionHealth,", "(ReadKind::SessionReport,"),
            (0, "intent.actor = human();", "// intent.actor = human();"),
            (0, "panel.safety.finish_step(op, outcome,", "panel.safety.skip(op, outcome,"),
            (0, "panel.safety.finish_step(operation, result,", "panel.safety.skip(operation, result,"),
            (0, "view.query_local(kind, title, cx)", '"view.query_local(kind, title, cx)"'),
            (1, "Some(ReadKind::SessionHealth)", "Some(ReadKind::SessionReport)"),
            (3, "crate::assisted::call(", "crate::other::call("),
            (4, "append_session_log(method, request, outcome);", "// append_session_log(method, request, outcome);"),
        ):
            with self.subTest(old=old):
                changed = sources.copy()
                self.assertIn(old, changed[index])
                changed[index] = changed[index].replace(old, new)
                with self.assertRaises(ValueError):
                    checker._event_routes(*changed)

    def test_required_event_tests_cannot_be_replaced_by_generic_tests(self):
        for cap_id in ("script.host_runtime", "session.operation_history", "script.check"):
            with self.subTest(cap=cap_id):
                data = copy.deepcopy(self.data)
                by_id(data, cap_id)["tests"] = by_id(data, "session.status")["tests"]
                self.assertViolation("缺少操作事件测试映射", data=data)

    def test_batch_cli_and_history_process_evidence_cannot_disappear(self):
        data = copy.deepcopy(self.data)
        batch = by_id(data, "calibration.batch_write")
        batch["cli"] = []
        batch["cli_note"] = "无批量写子命令"
        self.assertViolation("缺少 CLI write-batch 入口", data=data)
        for cap_id, name in (
            ("calibration.batch_write", "batch_cli_and_mcp_processes_keep_four_faults_without_retry"),
            ("session.operation_history", "history_gap_stops_mcp_and_requires_a_new_invitation"),
        ):
            data = copy.deepcopy(self.data)
            cap = by_id(data, cap_id)
            cap["tests"] = [t for t in cap["tests"] if t["name"] != name]
            self.assertViolation(f"缺少操作事件测试映射 {name}", data=data)

    def test_local_event_log_must_match_actual_responses_in_order(self):
        rows = []
        lines = []
        for index, tool in enumerate(checker.LOCAL_EVENT_TOOLS, 3):
            rejected = tool in ("script_check", "script_verify", "script_probe")
            rows.append({"id": index, "result": {"isError": rejected}})
            lines.append(f"- tools/call：{'error' if rejected else 'ok'} {tool}")
        log = {"text": "\n".join(lines)}
        rows.append({"id": 3 + len(lines), "result": {"contents": [log]}})
        checker._verify_local_event_log(rows)
        for changed in (lines[1:], lines[::-1], lines + lines[:1]):
            log["text"] = "\n".join(changed)
            with self.assertRaises(ValueError):
                checker._verify_local_event_log(rows)
        log["text"] = "\n".join(lines)
        rows[0]["result"]["isError"] = True
        with self.assertRaises(ValueError):
            checker._verify_local_event_log(rows)

    def test_strict_event_gate_requires_real_cli_and_runtime_evidence(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as temp:
            tools = Path(temp) / "tools.json"
            tools.write_text(json.dumps({"tools": self.tools}), encoding="utf-8")
            out = io.StringIO()
            with redirect_stdout(out):
                rc = checker.main(["--tools-json", str(tools), "--require-complete-events"])
        self.assertEqual(rc, 1)
        report = out.getvalue()
        self.assertIn("事件对账必须提供实际 CLI", report)

    def test_incomplete_or_duplicate_desktop_cases_fail(self):
        data = self.data["capabilities"]
        routes = {cap["mcp"]["tool"]: (cap["id"],cap["operation_events"]["route"])
                  for cap in data if cap["mcp"]["status"] == "implemented"}
        checker._approval_cases(ROOT, routes)
        routes["session_status"] = ("session.health", "desktop_approval")
        with self.assertRaises(ValueError):
            checker._approval_cases(ROOT, routes)

    def test_zero_tests_and_ignored_tests_cannot_pass_runtime_gate(self):
        from unittest.mock import patch
        for output in ("running 0 tests", "test " + checker.APPROVAL_MATRIX[1] + " ... ignored"):
            with patch.object(checker.subprocess, "run") as run:
                run.return_value.returncode = 0
                run.return_value.stdout = output
                with self.assertRaises(ValueError):
                    checker._run_event_tests(ROOT, Path("openape"))

    def test_contract_and_mcp_contract_breaks_are_rejected(self):
        cases = (
            (
                "session.channels.list",
                lambda cap: cap.pop("contract"),
                "contract 必须是对象",
            ),
            (
                "session.channels.list",
                lambda cap: cap.__setitem__("contract", []),
                "contract 必须是对象",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("input", " "),
                "contract.input 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("result", ""),
                "contract.result 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("errors", ""),
                "contract.errors 须为非空字符串列表",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("errors", ["ok", ""]),
                "contract.errors 须为非空字符串列表",
            ),
            (
                "session.channels.list",
                lambda cap: cap["contract"].__setitem__("errors", ["ok", 1]),
                "contract.errors 须为非空字符串列表",
            ),
            (
                "session.status",
                lambda cap: cap.pop("mcp"),
                "mcp 必须是对象",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"].__setitem__("status", "later"),
                "mcp.status 无效",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"].pop("contract"),
                "mcp.contract 必须是对象",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"].__setitem__("contract", []),
                "mcp.contract 必须是对象",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"].__setitem__("input_schema", []),
                "inputSchema 必须是对象",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "type", "array"
                ),
                "inputSchema.type 必须是 object",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"]["input_schema"].__setitem__(
                    "properties", []
                ),
                "inputSchema.properties 必须是对象",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"].__setitem__("result_type", "json"),
                "结果类型必须为 text",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"].__setitem__("scalar_only", "no"),
                "mcp.contract.scalar_only 必须是布尔值",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"].__setitem__("errors", []),
                "mcp.contract.errors 须为非空字符串列表",
            ),
            (
                "workbench.group",
                lambda cap: cap["mcp"]["contract"].__setitem__(
                    "errors", ["MCP_ARGUMENT", 1]
                ),
                "mcp.contract.errors 须为非空字符串列表",
            ),
            (
                "session.channels.list",
                lambda cap: cap.__setitem__("permissions", []),
                "permissions 必须是对象",
            ),
            (
                "session.channels.list",
                lambda cap: cap["permissions"].__setitem__(
                    "interaction_lease", "yes"
                ),
                "permissions.interaction_lease 必须是布尔值",
            ),
            (
                "session.channels.list",
                lambda cap: cap["permissions"].__setitem__("write_lease", None),
                "permissions.write_lease 必须是布尔值",
            ),
            (
                "session.channels.list",
                lambda cap: cap["permissions"].__setitem__(
                    "human_confirmation", 1
                ),
                "permissions.human_confirmation 必须是布尔值",
            ),
        )
        for cap_id, mutate, needle in cases:
            with self.subTest(cap_id=cap_id, needle=needle):
                data = copy.deepcopy(self.data)
                mutate(by_id(data, cap_id))
                self.assertViolation(needle, data=data)

    def test_tools_list_contract_breaks_are_rejected(self):
        def tool_named(tools, name):
            return next(tool for tool in tools if tool["name"] == name)

        cases = (
            ({}, "tools/list 结果缺少 tools 列表"),
            (["not-an-object"], "tools/list[0] 必须是对象"),
            (
                self.tools + [{"name": "bad name", "inputSchema": {"type": "object"}}],
                "工具名无效",
            ),
            (
                self.tools + [copy.deepcopy(self.tools[0])],
                "tools/list 工具重复",
            ),
            (
                self.tools + [{"name": "missing_schema"}],
                "缺少 inputSchema 对象",
            ),
        )
        for tools, needle in cases:
            with self.subTest(needle=needle):
                self.assertViolation(needle, tools=tools)

        status = copy.deepcopy(self.tools)
        tool_named(status, "session_status")["inputSchema"]["properties"] = {
            "extra": {"type": "string"}
        }
        self.assertViolation("session_status 必须无参数", tools=status)

        write = copy.deepcopy(self.tools)
        tool_named(write, "calibration_write")["inputSchema"].pop("required")
        self.assertViolation(
            "calibration_write 必须且只能要求 symbol/expected/value 三个参数",
            tools=write,
        )

        properties = copy.deepcopy(self.tools)
        tool_named(properties, "session_status")["inputSchema"]["properties"] = []
        self.assertViolation(
            "inputSchema.properties 必须是对象", tools=properties
        )

        extra = copy.deepcopy(self.tools)
        tool_named(extra, "calibration_write")["inputSchema"][
            "additionalProperties"
        ] = True
        self.assertViolation(
            "calibration_write 必须禁用额外参数", tools=extra
        )

        plain = copy.deepcopy(self.tools)
        tool_named(plain, "workbench_group")["inputSchema"] = []
        self.assertViolation("缺少 inputSchema 对象", tools=plain)

    def test_exemptions_and_gaps_must_be_explicit(self):
        # 缺口负例自行构造，避免实际工具上线后静默失去覆盖。
        fixture = copy.deepcopy(self.data)
        by_id(fixture, "session.channels.list")["mcp"] = {
            "status": "gap", "gap": "P10.14", "owner": "P10.14",
            "reason": "仅用于检查缺口约束的模拟条目",
        }
        tools = tools_for(fixture)
        cases = (
            (
                "workbench.visual.hover",
                lambda cap: cap["mcp"].__setitem__("reason", ""),
                "纯视觉豁免必须逐项写明理由",
            ),
            (
                "workbench.visual.hover",
                lambda cap: cap["mcp"].__setitem__("reason", "纯视觉"),
                "纯视觉豁免必须逐项写明理由",
            ),
            (
                "workbench.visual.hover",
                lambda cap: cap["mcp"].__setitem__("exemption", "visual"),
                "MCP 豁免类型必须为 pure_visual",
            ),
            (
                "workbench.visual.hover",
                lambda cap: cap["mcp"].__setitem__("gap", "P10.14"),
                "豁免能力不得再登记 MCP 缺口",
            ),
            (
                "workbench.visual.hover",
                lambda cap: cap["permissions"].__setitem__("write_lease", True),
                "纯视觉豁免不得申请 write_lease",
            ),
            (
                "workbench.visual.hover",
                lambda cap: cap["permissions"].__setitem__(
                    "interaction_lease", True
                ),
                "纯视觉豁免不得申请 interaction_lease",
            ),
            (
                "session.channels.list",
                lambda cap: cap["mcp"].__setitem__("gap", "later"),
                "MCP 缺口必须登记为 P10.14",
            ),
            (
                "session.channels.list",
                lambda cap: cap["mcp"].__setitem__("owner", ""),
                "mcp.owner 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["mcp"].__setitem__("reason", ""),
                "mcp.reason 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["mcp"].__setitem__("tool", "rogue_tool"),
                "非 implemented 能力不得声明 MCP 工具名",
            ),
        )
        for cap_id, mutate, needle in cases:
            with self.subTest(needle=needle):
                data = copy.deepcopy(fixture)
                mutate(by_id(data, cap_id))
                self.assertViolation(needle, data=data, tools=tools)

    def test_duplicate_ids_domains_and_versions_are_rejected(self):
        data = copy.deepcopy(self.data)
        data["capabilities"].append(copy.deepcopy(by_id(data, "session.status")))
        self.assertViolation("能力 ID 重复: session.status", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.status")["id"] = "Session.Status"
        self.assertViolation("能力 ID 非法", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.status")["domain"] = "calibration"
        self.assertViolation("与 ID 首段不一致", data=data)

        data = copy.deepcopy(self.data)
        data["schema_version"] = 2
        self.assertViolation("schema_version 必须为整数 1", data=data)

        data = copy.deepcopy(self.data)
        data["schema_version"] = True
        self.assertViolation("schema_version 必须为整数 1", data=data)

        data = copy.deepcopy(self.data)
        by_id(data, "session.channels.list")["mcp"] = copy.deepcopy(
            by_id(data, "session.status")["mcp"]
        )
        self.assertViolation("已登记到能力 session.status", data=data)

        self.assertViolation("能力清单顶层必须是 JSON 对象", data=[])

        data = copy.deepcopy(self.data)
        data["capabilities"] = []
        self.assertViolation("capabilities 必须是非空列表", data=data)

    def test_main_uses_tools_json_and_fails_closed(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(
            dir=ROOT / "tmp", prefix="check-capabilities-"
        ) as temp:
            path = Path(temp) / "tools.json"
            path.write_text(
                json.dumps({"result": {"tools": self.tools}}), encoding="utf-8"
            )
            with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()):
                code = checker.main(
                    ["--root", str(ROOT), "--tools-json", str(path)]
                )
            self.assertEqual(code, 0, out.getvalue())
            self.assertIn("OK:", out.getvalue())

            path.write_text(
                json.dumps({"result": {"tools": self.tools[:-1]}}),
                encoding="utf-8",
            )
            with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()):
                code = checker.main(
                    ["--root", str(ROOT), "--tools-json", str(path)]
                )
            self.assertEqual(code, 1)
            self.assertIn("VIOLATION:", out.getvalue())

    def test_main_rejects_contract_and_visibility_violations(self):
        (ROOT / "tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(
            dir=ROOT / "tmp", prefix="check-capabilities-bad-"
        ) as temp:
            data = copy.deepcopy(self.data)
            by_id(data, "session.channels.list")["contract"]["errors"] = []
            by_id(data, "workbench.group").pop("operation_events")
            capabilities = Path(temp) / "capabilities.json"
            capabilities.write_text(
                json.dumps(data, ensure_ascii=False), encoding="utf-8"
            )
            tools = Path(temp) / "tools.json"
            tools.write_text(
                json.dumps({"result": {"tools": self.tools}}), encoding="utf-8"
            )
            with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()):
                code = checker.main(
                    [
                        "--root",
                        str(ROOT),
                        "--capabilities",
                        str(capabilities),
                        "--tools-json",
                        str(tools),
                    ]
                )
            self.assertEqual(code, 1)
            self.assertIn("VIOLATION:", out.getvalue())
            self.assertIn("contract.errors 须为非空字符串列表", out.getvalue())
            self.assertIn("operation_events 必须是对象", out.getvalue())

    def test_main_fails_closed_for_human_event_and_contract_breaks(self):
        (ROOT / "tmp").mkdir(exist_ok=True)

        def break_human_symbol(data):
            by_id(data, "session.channels.list")["human"][0]["symbol"] = (
                "NoSuchHumanEntry"
            )

        def break_human_kind(data):
            by_id(data, "session.channels.list")["human"][0]["kind"] = [
                "desktop-ui"
            ]

        def break_event_status(data):
            by_id(data, "workbench.group")["operation_events"]["status"] = [
                "present"
            ]

        def break_mcp_contract(data):
            by_id(data, "session.status")["mcp"]["contract"]["input_schema"][
                "additionalProperties"
            ] = True

        cases = (
            (
                "人工入口符号",
                break_human_symbol,
                "找不到符号 NoSuchHumanEntry",
            ),
            (
                "人工入口类型",
                break_human_kind,
                "未知入口类型",
            ),
            (
                "操作事件",
                break_event_status,
                "operation_events.status 无效",
            ),
            (
                "MCP 契约",
                break_mcp_contract,
                "session_status 必须禁用额外参数",
            ),
        )
        with tempfile.TemporaryDirectory(
            dir=ROOT / "tmp", prefix="check-capabilities-adversarial-"
        ) as temp:
            capabilities = Path(temp) / "capabilities.json"
            tools = Path(temp) / "tools.json"
            tools.write_text(
                json.dumps({"result": {"tools": self.tools}}), encoding="utf-8"
            )
            for label, mutate, expected in cases:
                with self.subTest(label=label):
                    data = copy.deepcopy(self.data)
                    mutate(data)
                    capabilities.write_text(
                        json.dumps(data, ensure_ascii=False), encoding="utf-8"
                    )
                    with redirect_stdout(io.StringIO()) as out, redirect_stderr(
                        io.StringIO()
                    ):
                        code = checker.main(
                            [
                                "--root",
                                str(ROOT),
                                "--capabilities",
                                str(capabilities),
                                "--tools-json",
                                str(tools),
                            ]
                        )
                    self.assertEqual(code, 1, f"{label}: {out.getvalue()}")
                    self.assertIn("VIOLATION:", out.getvalue())
                    self.assertIn(expected, out.getvalue())


if __name__ == "__main__":
    unittest.main()
