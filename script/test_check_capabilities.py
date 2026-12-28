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


def by_id(data, cap_id):
    for cap in data["capabilities"]:
        if cap.get("id") == cap_id:
            return cap
    raise AssertionError(f"缺少能力 {cap_id}")


class CapabilityGateTests(unittest.TestCase):
    def setUp(self):
        self.data = load_data()
        self.tools = tools_for(self.data)

    def assertViolation(self, needle, data=None, tools=None):
        errors = checker.check(
            ROOT,
            self.data if data is None else data,
            self.tools if tools is None else tools,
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

    def test_operation_events_contract_and_diagnostics_must_be_complete(self):
        cases = (
            (
                "session.status",
                lambda cap: cap["operation_events"].__setitem__("note", ""),
                "operation_events.note 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].__setitem__("owner", ""),
                "operation_events.owner 不能为空",
            ),
            (
                "session.channels.list",
                lambda cap: cap["operation_events"].__setitem__("gap", ""),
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

    def test_exemptions_and_gaps_must_be_explicit(self):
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
                data = copy.deepcopy(self.data)
                mutate(by_id(data, cap_id))
                self.assertViolation(needle, data=data)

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


if __name__ == "__main__":
    unittest.main()
