"""diagnostics.py 的纯标准库测试。"""

from __future__ import annotations

import copy
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import diagnostics
import package_release as release


ROOT = Path(__file__).resolve().parents[1]
RELEASE_CRATES = ("daemon", "session", "script", "desktop-source", "xcp")
TRACE = [[1, "dto", 0], [2, "slow_consumer", 7], [9, "dto", 0], [10, "dto", 0]]
ORIGINAL = "a" * 64
CHANGED = "b" * 64
OTHER = "c" * 64

SECRETS = (
    "secret-instance-id",
    "secret-config-toml",
    "secret-message",
    "secret-next-action",
    "secret-source-id",
    "secret-origin",
)


def receipts() -> list[dict[str, object]]:
    return [
        {
            "request_id": 1,
            "status": "ok",
            "result": {
                "instance_id": SECRETS[0],
                "versions": [1],
            },
        },
        {
            "request_id": 2,
            "status": "ok",
            "result": {
                "config_revision": 0,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 3,
            "status": "ok",
            "result": {
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "origins": [SECRETS[5]],
                "valid": True,
            },
        },
        {
            "request_id": 4,
            "status": "error",
            "code": "probe_unavailable",
            "message": SECRETS[2],
            "next_action": SECRETS[3],
            "result": {
                "message": SECRETS[2],
                "ok": False,
            },
        },
        {
            "request_id": 5,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 1,
                    "digest": CHANGED,
                    "toml": SECRETS[1],
                },
                "digest": CHANGED,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-apply",
                "revision": 1,
            },
        },
        {
            "request_id": 6,
            "status": "ok",
            "result": {
                "config_revision": 1,
                "digest": CHANGED,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 7,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 2,
                    "digest": ORIGINAL,
                    "toml": SECRETS[1],
                },
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-restore",
                "revision": 2,
            },
        },
        {
            "request_id": 8,
            "status": "ok",
            "result": {
                "config_revision": 2,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 9,
            "status": "ok",
            "result": "exit",
        },
    ]


class RedactTests(unittest.TestCase):
    def test_returns_whitelisted_summary_without_sensitive_fields(self):
        report = diagnostics.redact(receipts())

        self.assertEqual(
            report,
            {
                "request_ids": list(range(1, 10)),
                "revisions": [0, 1, 2],
                "probe": "probe_unavailable",
                "restored": True,
            },
        )
        encoded = json.dumps(report, ensure_ascii=False)
        for secret in SECRETS:
            self.assertNotIn(secret, encoded)

    def test_rejects_wrong_request_id(self):
        rows = receipts()
        rows[4]["request_id"] = 6
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_wrong_probe_code(self):
        rows = receipts()
        rows[3]["code"] = "probe_ok"
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_rollback_digest_mismatch(self):
        rows = receipts()
        rollback = rows[6]["result"]
        self.assertIsInstance(rollback, dict)
        rollback["digest"] = OTHER
        rollback["config"]["digest"] = OTHER
        rows[7]["result"]["digest"] = OTHER
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_uncommitted_apply(self):
        rows = receipts()
        rows[4]["result"]["committed"] = False
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_missing_exit(self):
        rows = copy.deepcopy(receipts())
        rows.pop()
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)


def function_attributes(source: str, name: str) -> str:
    pattern = re.compile(
        rf"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+{re.escape(name)}\s*\(",
        re.MULTILINE,
    )
    matches = list(pattern.finditer(source))
    if len(matches) != 1:
        raise AssertionError(f"{name} 定义数量为 {len(matches)}")
    lines = source[:matches[0].start()].splitlines()
    if not lines:
        return ""
    blocks: list[str] = []
    cursor = len(lines) - 1
    while cursor >= 0:
        stripped = lines[cursor].strip()
        if not stripped or stripped.startswith("//"):
            cursor -= 1
            continue
        if not (stripped.startswith("#[") or stripped.endswith("]")):
            break
        end = cursor
        depth = 0
        start = end
        while start >= 0:
            text = lines[start]
            depth += text.count("[") - text.count("]")
            if text.lstrip().startswith("#[") and depth == 0:
                break
            start -= 1
        if start < 0 or not lines[start].lstrip().startswith("#["):
            break
        blocks.append("\n".join(lines[start:end + 1]))
        cursor = start - 1
    return "\n".join(reversed(blocks))


def manifest_fixture_digest(path: Path, fmt: str) -> str:
    data = path.read_bytes()
    if fmt == "text":
        data = data.decode("utf-8").replace("\r\n", "\n").encode("utf-8")
    return hashlib.sha256(data).hexdigest()


def manifest_set_digest(entries: list[dict[str, str]]) -> str:
    lines = "".join(
        f"{entry['path']}\t{entry['format']}\t{entry['sha256']}\n"
        for entry in sorted(entries, key=lambda item: item["path"])
    )
    return hashlib.sha256(lines.encode("utf-8")).hexdigest()


def sync_manifest_counts(document: dict[str, object]) -> None:
    cases = document["cases"]
    document["case_count"] = len(cases)
    document["platform_case_counts"] = {
        platform: sum(platform in case["platforms"] for case in cases)
        for platform in diagnostics.PLATFORMS
    }


def make_symlink(target: Path, link: Path) -> bool:
    try:
        os.symlink(target, link)
    except (AttributeError, NotImplementedError, OSError):
        return False
    return True


def minimal_manifest(root: Path) -> dict[str, object]:
    source = root / "crates" / "cli" / "SKILL.md"
    source.parent.mkdir(parents=True, exist_ok=True)
    source.write_text("guide fixture\n", encoding="utf-8")
    entry = {
        "path": "crates/cli/SKILL.md",
        "format": "text",
        "sha256": manifest_fixture_digest(source, "text"),
    }
    return {
        "schema_version": 1,
        "scope": "M9-software",
        "excluded_scopes": ["M10-HW"],
        "platforms": ["linux", "windows"],
        "layers": ["design", "compile", "integration", "package"],
        "simulations": [
            "software", "virtual-bus", "udp-sim-ecu",
            "native-fake", "udp-probe", "replay",
        ],
        "package_paths": {"crates/cli/SKILL.md": "skills/openape-session/SKILL.md"},
        "case_count": 1,
        "platform_case_counts": {"linux": 1, "windows": 1},
        "cases": [{
            "scope": "M9-software",
            "step": "M9-04",
            "target": "session-guide",
            "test": "guide_and_reacquire",
            "platforms": ["linux", "windows"],
            "layer": "package",
            "simulation": "software",
            "fixtures": [entry],
            "fixture_sha256": manifest_set_digest([entry]),
            "injection": "写入临时指南夹具",
            "expectation": {
                "verdict": "passed",
                "outcome": "指南哈希与固定操作可独立复算",
                "ops": ["effective", "exit"],
                "summary": {
                    "request_ids": [1, 2],
                    "revisions": [0, 1, 2],
                    "probe": "probe_unavailable",
                    "restored": True,
                    "reacquired": True,
                    "demo_restored": True,
                    "backlog": copy.deepcopy(diagnostics.SUMMARY["backlog"]),
                    "udp_fault": copy.deepcopy(diagnostics.SUMMARY["udp_fault"]),
                },
            },
            "forbidden_side_effects": ["不得越出临时目录"],
            "cleanup": ["删除临时清单与指南夹具"],
        }],
    }


class ManifestTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-manifest-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    @staticmethod
    def manifest() -> dict[str, object]:
        return copy.deepcopy(diagnostics.load_manifest())

    def test_manifest_is_separate_cwd_independent_and_frozen(self):
        self.assertEqual(diagnostics.MANIFEST_PATH.name, "diagnostics_manifest.json")
        self.assertEqual(
            diagnostics.MANIFEST_PATH.parent,
            Path(diagnostics.__file__).resolve().parent,
        )
        self.assertTrue(diagnostics.MANIFEST_PATH.is_absolute())
        before = Path.cwd()
        os.chdir(self.root)
        try:
            loaded = diagnostics.load_manifest()
        finally:
            os.chdir(before)
        self.assertEqual(loaded, diagnostics.load_manifest())
        self.assertEqual(loaded["schema_version"], 1)
        self.assertEqual(loaded["scope"], "M9-software")
        self.assertEqual(loaded["excluded_scopes"], ["M10-HW"])
        self.assertEqual(loaded["platforms"], ["linux", "windows"])
        self.assertEqual(loaded["layers"], ["design", "compile", "integration", "package"])
        self.assertEqual(loaded["simulations"], [
            "software", "virtual-bus", "udp-sim-ecu",
            "native-fake", "udp-probe", "replay",
        ])
        self.assertEqual(loaded["case_count"], 121)
        self.assertEqual(loaded["platform_case_counts"], {"linux": 121, "windows": 121})
        self.assertEqual(len(loaded["cases"]), 121)

    def test_manifest_cases_have_unique_keys_complete_fields_and_recomputable_fixtures(self):
        manifest = self.manifest()
        cases = manifest["cases"]
        keys = [(case["step"], case["target"], case["test"]) for case in cases]
        self.assertEqual(len(keys), len(set(keys)))
        platform_keys = [
            (case["step"], case["target"], case["test"], platform)
            for case in cases
            for platform in case["platforms"]
        ]
        self.assertEqual(len(platform_keys), len(set(platform_keys)))
        self.assertEqual(len(platform_keys), 242)
        self.assertIn("M5-30.03", {case["step"] for case in cases})

        for case in cases:
            for field in (
                "scope", "step", "target", "test", "platforms", "layer", "simulation",
                "fixtures", "fixture_sha256", "injection", "expectation",
                "forbidden_side_effects", "cleanup",
            ):
                self.assertIn(field, case, f"{case['target']}::{case['test']}")
            self.assertEqual(case["scope"], "M9-software")
            self.assertNotIn("M10-HW", case["step"])
            self.assertRegex(case["step"], r"^(?:M5-30|M9(?:-\d{2})?)(?:\.\d{2})?$")
            self.assertEqual(case["platforms"], ["linux", "windows"])
            self.assertIn(case["layer"], manifest["layers"])
            self.assertIn(case["simulation"], manifest["simulations"])
            self.assertTrue(case["fixtures"])
            self.assertEqual(
                len({entry["path"] for entry in case["fixtures"]}),
                len(case["fixtures"]),
            )
            for entry in case["fixtures"]:
                path = ROOT.joinpath(*entry["path"].split("/"))
                actual = manifest_fixture_digest(path, entry["format"])
                self.assertEqual(actual, entry["sha256"], f"{case['test']}: {entry['path']}")
                self.assertEqual(
                    diagnostics.fixture_file_digest(path, entry["format"]),
                    actual,
                )
            self.assertEqual(
                case["fixture_sha256"],
                manifest_set_digest(case["fixtures"]),
            )
            self.assertEqual(
                diagnostics.fixture_set_digest(case["fixtures"]),
                case["fixture_sha256"],
            )
            self.assertTrue(case["injection"].strip())
            self.assertEqual(case["expectation"]["verdict"], "passed")
            self.assertTrue(case["expectation"]["outcome"].strip())
            self.assertTrue(case["forbidden_side_effects"])
            self.assertTrue(case["cleanup"])
            self.assertTrue(all(item.strip() for item in case["forbidden_side_effects"]))
            self.assertTrue(all(item.strip() for item in case["cleanup"]))

        guide = [case for case in cases if case["target"] == diagnostics.GUIDE]
        self.assertEqual(len(guide), 1)
        self.assertEqual((guide[0]["step"], guide[0]["test"]), ("M9-04", "guide_and_reacquire"))
        self.assertEqual(guide[0]["layer"], "package")
        self.assertEqual(guide[0]["simulation"], "software")
        self.assertEqual(guide[0]["expectation"]["ops"], list(diagnostics.GUIDE_OPS))
        self.assertEqual(diagnostics.SUMMARY, guide[0]["expectation"]["summary"])
        self.assertEqual(
            diagnostics.CASES,
            tuple(
                (case["step"], case["target"], case["test"])
                for case in cases if case["target"] != diagnostics.GUIDE
            ),
        )
        self.assertEqual(
            diagnostics.RECOVERY,
            {case["test"]: case["recovery"] for case in cases if "recovery" in case},
        )

    def test_manifest_rejects_missing_extra_duplicate_and_platform_count_drift(self):
        base = self.manifest()

        missing = copy.deepcopy(base)
        missing["cases"].pop(1)
        with self.assertRaisesRegex(ValueError, "数量"):
            diagnostics.validate_manifest(missing)

        extra = copy.deepcopy(base)
        extra_case = copy.deepcopy(extra["cases"][1])
        extra_case["test"] = "extra_manifest_case"
        extra["cases"].append(extra_case)
        with self.assertRaisesRegex(ValueError, "数量"):
            diagnostics.validate_manifest(extra)

        duplicate = copy.deepcopy(base)
        duplicate["cases"].append(copy.deepcopy(duplicate["cases"][1]))
        sync_manifest_counts(duplicate)
        with self.assertRaisesRegex(ValueError, "重复"):
            diagnostics.validate_manifest(duplicate)

        duplicate_platform = copy.deepcopy(base)
        duplicate_platform["cases"][1]["platforms"] = ["linux", "linux"]
        with self.assertRaisesRegex(ValueError, "platforms"):
            diagnostics.validate_manifest(duplicate_platform)

        wrong_order = copy.deepcopy(base)
        wrong_order["cases"][1]["platforms"] = ["windows", "linux"]
        with self.assertRaisesRegex(ValueError, "顺序"):
            diagnostics.validate_manifest(wrong_order)

        platform_drift = copy.deepcopy(base)
        platform_drift["cases"][1]["platforms"] = ["linux"]
        with self.assertRaisesRegex(ValueError, "平台用例数量"):
            diagnostics.validate_manifest(platform_drift)

        no_guide = copy.deepcopy(base)
        no_guide["cases"] = [
            case for case in no_guide["cases"] if case["target"] != diagnostics.GUIDE
        ]
        sync_manifest_counts(no_guide)
        with self.assertRaisesRegex(ValueError, "随包指南用例缺失或重复"):
            diagnostics.validate_manifest(no_guide)

        two_guides = copy.deepcopy(base)
        second_guide = copy.deepcopy(two_guides["cases"][-1])
        second_guide["test"] = "guide_extra"
        two_guides["cases"].append(second_guide)
        sync_manifest_counts(two_guides)
        with self.assertRaisesRegex(ValueError, "随包指南用例缺失或重复"):
            diagnostics.validate_manifest(two_guides)

    def test_manifest_rejects_missing_extra_fields_scope_and_invalid_values(self):
        base = self.manifest()
        mutations = (
            ("missing_field", lambda case: case.pop("injection"), "缺少字段"),
            ("extra_field", lambda case: case.__setitem__("unexpected", True), "多余字段"),
            ("wrong_scope", lambda case: case.__setitem__("scope", "M10-HW"), "scope"),
            ("wrong_step", lambda case: case.__setitem__("step", "M10-HW.01"), "step"),
            ("wrong_platform", lambda case: case.__setitem__("platforms", ["linux", "vendor"]),
             "platforms"),
            ("wrong_layer", lambda case: case.__setitem__("layer", "vendor"), "layer"),
            ("wrong_simulation", lambda case: case.__setitem__("simulation", "vendor"),
             "simulation"),
            ("empty_injection", lambda case: case.__setitem__("injection", ""), "injection"),
            ("empty_outcome", lambda case: case["expectation"].__setitem__("outcome", ""),
             "outcome"),
            ("wrong_verdict", lambda case: case["expectation"].__setitem__("verdict", "skipped"),
             "verdict"),
            ("empty_forbidden",
             lambda case: case.__setitem__("forbidden_side_effects", []),
             "forbidden_side_effects"),
            ("duplicate_cleanup",
             lambda case: case.__setitem__("cleanup", ["同一项", "同一项"]),
             "cleanup"),
        )
        for name, mutate, message in mutations:
            with self.subTest(name=name):
                document = copy.deepcopy(base)
                mutate(document["cases"][1])
                with self.assertRaisesRegex(ValueError, message):
                    diagnostics.validate_manifest(document)

        top_level = (
            ("wrong_scope", lambda doc: doc.__setitem__("scope", "M10-HW"), "scope"),
            ("missing_exclusion", lambda doc: doc.__setitem__("excluded_scopes", ["M9-software"]),
             "M10-HW"),
            ("bad_case_count", lambda doc: doc.__setitem__("case_count", True), "case_count"),
            ("bad_platform_counts",
             lambda doc: doc.__setitem__("platform_case_counts", {"linux": 61}),
             "platform_case_counts"),
        )
        for name, mutate, message in top_level:
            with self.subTest(name=name):
                document = copy.deepcopy(base)
                mutate(document)
                with self.assertRaisesRegex(ValueError, message):
                    diagnostics.validate_manifest(document)

        guide_mutations = (
            ("guide_layer",
             lambda case: case.__setitem__("layer", "integration"),
             "随包指南执行层或模拟链路不符"),
            ("guide_source", lambda case: (case.__setitem__("fixtures", [
                {
                    "path": "fixtures/elf/test.elf",
                    "format": "binary",
                    "sha256": manifest_fixture_digest(ROOT / "fixtures/elf/test.elf", "binary"),
                },
            ]), case.__setitem__("fixture_sha256", manifest_set_digest(case["fixtures"]))),
             "随包指南用例缺少指南源文件"),
        )
        for name, mutate, message in guide_mutations:
            with self.subTest(name=name):
                document = copy.deepcopy(base)
                mutate(document["cases"][-1])
                with self.assertRaisesRegex(ValueError, message):
                    diagnostics.validate_manifest(document)

        package_mutations = (
            ("guide_mapping", lambda doc: doc["package_paths"].pop(diagnostics.GUIDE_SOURCE),
             "随包指南路径映射不符"),
            ("duplicate_destination", lambda doc: doc["package_paths"].__setitem__(
                "fixtures/elf/test.elf", "demo/typical.dbc"), "包内夹具路径重复"),
            ("unused_mapping", lambda doc: doc["package_paths"].__setitem__(
                "fixtures/mf4/golden.minimal.mf4", "demo/golden.minimal.mf4"),
             "未冻结的夹具"),
        )
        for name, mutate, message in package_mutations:
            with self.subTest(name=name):
                document = copy.deepcopy(base)
                mutate(document)
                with self.assertRaisesRegex(ValueError, message):
                    diagnostics.validate_manifest(document)

    def test_manifest_rejects_tampered_fixture_digests_conflicts_and_unsafe_paths(self):
        base = self.manifest()
        mutations = (
            ("fixture_sha", lambda case: case["fixtures"][0].__setitem__("sha256", "0" * 64),
             "夹具摘要不匹配"),
            ("case_fixture_sha", lambda case: case.__setitem__("fixture_sha256", "0" * 64),
             "fixture_sha256"),
            ("parent", lambda case: case["fixtures"][0].__setitem__("path", "../outside.txt"),
             "非法"),
            ("absolute", lambda case: case["fixtures"][0].__setitem__("path", "/tmp/outside.txt"),
             "非法"),
            ("backslash",
             lambda case: case["fixtures"][0].__setitem__("path", "fixtures\\elf\\test.elf"),
             "非法"),
            ("drive", lambda case: case["fixtures"][0].__setitem__("path", "C:/fixtures/test.elf"),
             "非法"),
            ("dot", lambda case: case["fixtures"][0].__setitem__("path", "fixtures/./x"),
             "非法"),
            ("empty_fixtures", lambda case: case.__setitem__("fixtures", []), "fixtures"),
        )
        for name, mutate, message in mutations:
            with self.subTest(name=name):
                document = copy.deepcopy(base)
                mutate(document["cases"][1])
                with self.assertRaisesRegex(ValueError, message):
                    diagnostics.validate_manifest(document)

        conflict = copy.deepcopy(base)
        first_index, second_index = next(
            (first, second)
            for first, left in enumerate(conflict["cases"])
            for second, right in enumerate(conflict["cases"])
            if first < second
            and len(left["fixtures"]) == 1
            and len(right["fixtures"]) == 1
            and left["fixtures"][0]["path"] == right["fixtures"][0]["path"]
        )
        conflict["cases"][second_index]["fixtures"][0]["format"] = (
            "binary" if conflict["cases"][first_index]["fixtures"][0]["format"] == "text"
            else "text"
        )
        with self.assertRaisesRegex(ValueError, "夹具格式冲突"):
            diagnostics.validate_manifest(conflict)

        minimal = minimal_manifest(self.root)
        diagnostics.validate_manifest(minimal, root=self.root)
        fixture = self.root / "crates" / "cli" / "SKILL.md"
        target = self.root / "real-skill.md"
        target.write_bytes(fixture.read_bytes())
        fixture.unlink()
        if make_symlink(target, fixture):
            with self.assertRaisesRegex(ValueError, "符号链接"):
                diagnostics.validate_manifest(minimal, root=self.root)

    def test_load_manifest_rejects_malformed_duplicate_nonfinite_and_symlink(self):
        minimal = minimal_manifest(self.root)
        valid = self.root / "manifest.json"
        valid.write_text(json.dumps(minimal), encoding="utf-8")
        self.assertEqual(diagnostics.load_manifest(valid, root=self.root), minimal)

        nonfinite = copy.deepcopy(minimal)
        nonfinite["cases"][0]["recovery"] = {"value": float("nan")}
        invalid = {
            "malformed": "{broken",
            "nonfinite": json.dumps(nonfinite),
            "duplicate_key": json.dumps(minimal)[:-1] + ', "scope": "M9-software"}',
            "non_utf8": b"\xff\xfe",
        }
        for name, content in invalid.items():
            with self.subTest(name=name):
                path = self.root / f"{name}.json"
                if isinstance(content, bytes):
                    path.write_bytes(content)
                else:
                    path.write_text(content, encoding="utf-8")
                with self.assertRaises(ValueError):
                    diagnostics.load_manifest(path, root=self.root)

        with self.assertRaisesRegex(ValueError, "缺少诊断预期清单"):
            diagnostics.load_manifest(self.root / "missing.json", root=self.root)
        link = self.root / "manifest-link.json"
        if make_symlink(valid, link):
            with self.assertRaisesRegex(ValueError, "符号链接"):
                diagnostics.load_manifest(link, root=self.root)

    def test_text_fixture_digest_normalizes_crlf_but_binary_digest_does_not(self):
        lf = self.root / "fixture.txt"
        lf.write_bytes(b"line1\nline2\n")
        crlf = self.root / "fixture-crlf.txt"
        crlf.write_bytes(b"line1\r\nline2\r\n")
        self.assertEqual(
            diagnostics.fixture_file_digest(lf, "text"),
            diagnostics.fixture_file_digest(crlf, "text"),
        )
        self.assertNotEqual(
            diagnostics.fixture_file_digest(lf, "binary"),
            diagnostics.fixture_file_digest(crlf, "binary"),
        )
        non_utf8 = self.root / "fixture.bin"
        non_utf8.write_bytes(b"\xff\xfe")
        with self.assertRaisesRegex(ValueError, "UTF-8"):
            diagnostics.fixture_file_digest(non_utf8, "text")

    def test_package_paths_match_release_layout_and_verify_packaged_fixtures(self):
        manifest = self.manifest()
        layout = {
            source.relative_to(ROOT).as_posix(): f"skills/{name}/SKILL.md"
            for name, source in release.SKILLS.items()
        }
        layout.update({
            source.relative_to(ROOT).as_posix(): f"demo/{name}"
            for name, source in release.FIXTURES.items()
        })
        for source, destination in manifest["package_paths"].items():
            with self.subTest(source=source):
                self.assertIn(source, layout)
                self.assertEqual(destination, layout[source])
                self.assertIn(destination, release.REQUIRED)
                self.assertTrue((ROOT / source).is_file())
        self.assertEqual(
            manifest["package_paths"][diagnostics.GUIDE_SOURCE],
            diagnostics.GUIDE_PACKAGE_PATH,
        )
        for source in (
            "fixtures/a2l/elf-export-golden.a2l",
            "fixtures/dbc/typical.dbc",
            "fixtures/elf/test.elf",
        ):
            self.assertEqual(manifest["package_paths"][source], layout[source])

        package = self.root / "package"
        for source, destination in manifest["package_paths"].items():
            target = package.joinpath(*destination.split("/"))
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((ROOT / source).read_bytes())
        diagnostics.verify_package_fixtures(package, manifest["cases"])

        text_fixture = package / "demo" / "typical.dbc"
        original_text = text_fixture.read_bytes()
        text_fixture.write_bytes(original_text + b"tampered\n")
        with self.assertRaisesRegex(ValueError, "候选包夹具摘要"):
            diagnostics.verify_package_fixtures(package, manifest["cases"])
        text_fixture.write_bytes(original_text)

        binary_fixture = package / "demo" / "test.elf"
        original_binary = binary_fixture.read_bytes()
        binary_fixture.write_bytes(original_binary + b"\x00")
        with self.assertRaisesRegex(ValueError, "候选包夹具摘要"):
            diagnostics.verify_package_fixtures(package, manifest["cases"])
        binary_fixture.write_bytes(original_binary)

        skill = package / "skills" / "openape-session" / "SKILL.md"
        original_skill = skill.read_bytes()
        skill.unlink()
        with self.assertRaisesRegex(ValueError, "不存在"):
            diagnostics.verify_package_fixtures(package, manifest["cases"])
        skill.write_bytes(original_skill)

        symlink_target = package / "demo" / "real-typical.dbc"
        symlink_target.write_bytes(original_text)
        symlink_path = package / "demo" / "typical.dbc"
        symlink_path.unlink()
        if make_symlink(symlink_target, symlink_path):
            with self.assertRaisesRegex(ValueError, "符号链接"):
                diagnostics.verify_package_fixtures(package, manifest["cases"])
            symlink_path.unlink()
        symlink_path.write_bytes(original_text)

        link = self.root / "package-link"
        if make_symlink(package, link):
            with self.assertRaisesRegex(ValueError, "候选包目录无效"):
                diagnostics.verify_package_fixtures(link, manifest["cases"])


class CatalogTests(unittest.TestCase):
    def test_cases_are_unique_and_targets_are_sorted(self):
        self.assertEqual(diagnostics.CASES, tuple(dict.fromkeys(diagnostics.CASES)))
        self.assertEqual(
            diagnostics.TARGETS,
            sorted({target for _, target, _ in diagnostics.CASES}),
        )
        self.assertEqual(
            len({f"{step}/{target}/{name}" for step, target, name in diagnostics.CASES}),
            len(diagnostics.CASES),
        )
        self.assertEqual(
            len({f"{target}-{name}.log" for _, target, name in diagnostics.CASES}),
            len(diagnostics.CASES),
        )
        self.assertEqual(len({name for _, _, name in diagnostics.CASES}), len(diagnostics.CASES))
        self.assertTrue(set(diagnostics.RECOVERY) <= {name for _, _, name in diagnostics.CASES})
        self.assertNotIn(diagnostics.GUIDE, diagnostics.TARGETS)
        self.assertEqual(len(diagnostics.GUIDE_OPS), len(diagnostics.SUMMARY["request_ids"]))

    def test_packaged_guide_commands_match_frozen_operations(self):
        source = (ROOT / "crates" / "cli" / "SKILL.md").read_text(encoding="utf8")
        commands = diagnostics.guide_commands(source)
        self.assertEqual(len(commands), len(diagnostics.GUIDE_OPS))
        self.assertEqual(
            [json.loads(line)["op"] for line in commands],
            list(diagnostics.GUIDE_OPS),
        )

    def test_required_m9_expansion_cases_are_present(self):
        cases = {(target, name) for _, target, name in diagnostics.CASES}
        expected = {
            ("script_intent", "rejections_never_touch_the_device"),
            ("script_intent", "accepted_intent_goes_through_the_write_entry_and_leaves_audit"),
            ("script_intent", "unknown_device_outcome_is_unconfirmed_and_not_replayed"),
            ("vectors", "compile_error_carries_phase_code_and_location"),
            ("vectors", "wire_roundtrip_and_rejections"),
            ("isolation", "infinite_loop_is_killed_and_host_continues"),
            ("isolation", "memory_exhaustion_is_a_contained_error"),
            ("isolation", "compile_failure_stays_local"),
            ("isolation", "state_and_engine_survive_a_worker_kill"),
            ("sandbox", "escape_attempts_all_fail_without_side_effects"),
            ("lifecycle", "corrupted_artifact_is_recompiled_and_never_executed"),
            ("mixed", "one_log_one_clock_and_one_catalog"),
            ("recording", "missing_file_is_not_found"),
            ("adapter", "a_new_service_declares_its_capabilities_and_negotiates"),
            ("control", "udp_link_switches_measurements_without_restarting_the_stream"),
            ("control", "reconnect_restores_runtime_daq_lists_and_refreshes_capabilities"),
            ("control", "reconnect_exhaustion_stays_offline_after_configured_attempts"),
            ("control", "disconnect_during_reconnect_backoff_cancels_immediately"),
            ("transaction", "mixed_calibrations_unknown_result_restores_without_replaying_batch"),
            ("transaction", "mixed_calibrations_repeated_loss_reports_unconfirmed_restores"),
            ("script_intent", "script_audits_are_private_to_each_fixture"),
            ("script_intent", "idle_state_release_does_not_retain_app_state"),
            ("script_intent", "duplicate_attach_is_rejected"),
            ("script_intent", "shutdown_is_idempotent"),
            ("script_intent", "shutdown_flushes_final_report"),
            ("isolation", "supervisor_roundtrip_through_real_process"),
            ("isolation", "roles_refuse_the_other_roles_requests"),
        }
        self.assertTrue(expected <= cases, expected - cases)

    def test_every_target_exists_in_prepared_crates(self):
        for target in diagnostics.TARGETS:
            matches = [
                crate for crate in RELEASE_CRATES
                if (ROOT / "crates" / crate / "tests" / f"{target}.rs").is_file()
            ]
            self.assertEqual(len(matches), 1, f"{target}: {matches}")

    def test_every_case_is_unignored_and_portable(self):
        for _, target, name in diagnostics.CASES:
            (crate,) = [
                crate for crate in RELEASE_CRATES
                if (ROOT / "crates" / crate / "tests" / f"{target}.rs").is_file()
            ]
            source = (ROOT / "crates" / crate / "tests" / f"{target}.rs").read_text(encoding="utf8")
            attributes = function_attributes(source, name)
            self.assertRegex(attributes, r"#\[(?:tokio::)?test\b", f"{target}::{name}")
            self.assertNotIn("#[ignore", attributes, f"{target}::{name}")
            self.assertNotIn("#[cfg", attributes, f"{target}::{name}")


class PlanTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.commit = "a" * 40
        self.platform = "linux"
        tests = self.root / ("tests-" + self.platform)
        tests.mkdir()
        (tests / "build.json").write_text(json.dumps(dict(commit=self.commit, platform=self.platform)))
        for target in diagnostics.TARGETS:
            (tests / diagnostics.executable(self.platform, target)).write_bytes(target.encode())

    def test_plan_marks_expanded_targets_and_execution_conditions(self):
        package_hash = "f" * 64
        manifest = diagnostics.load_manifest()
        frozen = {(case["target"], case["test"]): case for case in manifest["cases"]}
        rows = diagnostics.plan(self.root, self.platform, self.commit, package_hash)
        self.assertEqual(len(rows), manifest["case_count"])
        self.assertEqual(len(rows), len(diagnostics.CASES) + 1)
        by_key = {(row["target"], row["expected"]): row for row in rows}
        for step, target, name in diagnostics.CASES:
            row = by_key[(target, name)]
            case = frozen[(target, name)]
            self.assertEqual(row["case_id"], f"{step}/{target}/{name}/{self.platform}")
            self.assertEqual(row["scope"], case["scope"])
            self.assertEqual(row["step"], step)
            self.assertEqual(row["layer"], "package" if target == "runtime_e2e" else "integration")
            self.assertEqual(row["attachment"], f"{target}-{name}.log")
            self.assertEqual(row["manifest_sha256"], package_hash)
            self.assertEqual(row["fixtures"], case["fixtures"])
            self.assertEqual(row["fixture_sha256"], case["fixture_sha256"])
            self.assertEqual(row["injection"], case["injection"])
            self.assertEqual(row["expectation"], case["expectation"])
            self.assertEqual(row["forbidden_side_effects"], case["forbidden_side_effects"])
            self.assertEqual(row["cleanup"], case["cleanup"])
            self.assertEqual(row.get("recovery"), case.get("recovery"))
            self.assertEqual(
                row["input_sha256"],
                hashlib.sha256(target.encode()).hexdigest(),
            )
        self.assertEqual(
            by_key[("script_intent", "rejections_never_touch_the_device")]["simulation"],
            "udp-sim-ecu",
        )
        self.assertEqual(
            by_key[("mixed", "one_log_one_clock_and_one_catalog")]["simulation"],
            "replay",
        )
        self.assertEqual(
            by_key[("recording", "missing_file_is_not_found")]["simulation"],
            "software",
        )
        crash = (
            "runtime_e2e",
            "crash_preserves_completed_recording_and_audit_without_replaying_writes",
        )
        self.assertEqual(by_key[crash]["simulation"], "virtual-bus")
        self.assertEqual(
            by_key[("runtime_e2e", "dynamic_udp_session_records_and_reopens_mf4")]["simulation"],
            "udp-sim-ecu",
        )
        guide = by_key[(diagnostics.GUIDE, "guide_and_reacquire")]
        guide_case = frozen[(diagnostics.GUIDE, "guide_and_reacquire")]
        self.assertEqual(guide["layer"], "package")
        self.assertEqual(guide["simulation"], "software")
        self.assertEqual(guide["input_sha256"], package_hash)
        self.assertEqual(guide["expectation"], guide_case["expectation"])
        self.assertEqual(guide["fixtures"], guide_case["fixtures"])

    def test_plan_does_not_depend_on_cwd(self):
        rows = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        cwd = Path.cwd()
        os.chdir(self.root)
        try:
            again = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        finally:
            os.chdir(cwd)
        self.assertEqual(again, rows)

    def test_fixture_digest_tracks_matching_test_binary(self):
        before = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        target = "demo"
        other = "transaction"
        binary = self.root / ("tests-" + self.platform) / diagnostics.executable(self.platform, target)
        binary.write_bytes(b"changed-fixture")
        after = diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        before_rows = {(row["target"], row["expected"]): row for row in before}
        after_rows = {(row["target"], row["expected"]): row for row in after}
        for key, row in before_rows.items():
            if key[0] == target:
                self.assertEqual(
                    after_rows[key]["input_sha256"],
                    hashlib.sha256(b"changed-fixture").hexdigest(),
                )
                self.assertNotEqual(after_rows[key]["input_sha256"], row["input_sha256"])
                self.assertEqual(after_rows[key]["expected"], key[1])
                self.assertIn(f"-{key[1]}.log", after_rows[key]["attachment"])
            elif key[0] == other:
                self.assertEqual(after_rows[key], row)

    def test_plan_rejects_wrong_build_missing_or_symlinked_fixture(self):
        build = self.root / ("tests-" + self.platform) / "build.json"
        original = build.read_bytes()
        build.write_text(json.dumps(dict(commit="b" * 40, platform=self.platform)))
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        build.write_bytes(original)

        target = self.root / ("tests-" + self.platform) / diagnostics.executable(self.platform, "demo")
        target.unlink()
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)
        target.write_bytes(b"demo")

        other = target.with_name("other")
        other.write_bytes(b"other")
        target.unlink()
        try:
            os.symlink(other, target)
        except (AttributeError, NotImplementedError, OSError):
            return
        with self.assertRaises(ValueError):
            diagnostics.plan(self.root, self.platform, self.commit, "f" * 64)


class RunTests(unittest.TestCase):
    def test_listener_must_refuse_an_actual_connection(self):
        with diagnostics.socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(64)
            address = listener.getsockname()
            with self.assertRaisesRegex(ValueError, "监听端口"):
                diagnostics._check_listener_closed(address)
            client, _ = listener.accept()
            client.close()
        self.assertEqual(diagnostics._check_listener_closed(address), 1)

    def test_device_locks_must_be_reacquirable(self):
        with tempfile.TemporaryDirectory() as folder:
            directory = Path(folder) / "openape-locks"
            directory.mkdir()
            path = directory / "64656d6f-61.lock"
            with path.open("w+b") as stream:
                if os.name == "nt":
                    import msvcrt
                    msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(stream, fcntl.LOCK_EX)
                with self.assertRaisesRegex(ValueError, "设备锁"):
                    diagnostics._check_device_locks(folder)
            self.assertEqual(diagnostics._check_device_locks(folder), 1)


    @staticmethod
    def run_fixtures():
        path = ROOT / "crates" / "script" / "tests" / "isolation.rs"
        return [{
            "path": "crates/script/tests/isolation.rs",
            "format": "text",
            "sha256": manifest_fixture_digest(path, "text"),
        }]

    def test_run_injects_package_daemon_and_script_worker(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            (package / "COMMIT").write_text("a" * 40, encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            cases = [{
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
                "input_sha256": hashlib.sha256(b"test").hexdigest(),
                "fixtures": self.run_fixtures(),
            }]
            with (
                patch.object(diagnostics, "plan", return_value=cases),
                patch.object(diagnostics, "_write_stage"),
                patch.object(diagnostics, "verify", return_value=1),
                patch.object(diagnostics, "_run_test") as run,
            ):
                run.side_effect = self.fake_run
                self.assertEqual(diagnostics.run(root, "linux", "a" * 40), 1)
            env = run.call_args.kwargs["env"]
            self.assertEqual(env["OPENAPE_TEST_DAEMON"], str(package / "openaped"))
            self.assertEqual(
                env["OPENAPE_TEST_WORKER"],
                str(package / "openape-script-worker"),
            )
            self.assertEqual(
                env["OPENAPE_TEST_SCRIPT_WORKER"],
                str(package / "openape-script-worker"),
            )
            self.assertFalse(Path(env["TMPDIR"]).exists())
            rows = json.loads((root / "diagnostics-linux" / "results.json").read_text(encoding="utf8"))
            self.assertEqual(rows[0]["observed"]["scope"], diagnostics.TEST_SCOPE)
            self.assertEqual(rows[0]["observed"]["passed"], 1)
            self.assertEqual(rows[0]["cleanup_receipt"], diagnostics.cleanup_receipt(
                diagnostics.TEST_SCOPE, 0, descendants=0, locks=0, listeners=0, ports=[]) | {"case_id": rows[0]["case_id"], "attachment_sha256": rows[0]["sha256"]})

    @staticmethod
    def fake_run(binary, row, output, **kwargs):
        output.write((
            "running 1 test\n"
            "test compile_failure_stays_local ... ok\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
            "0 filtered out; finished in 0.00s\n"
        ).encode())
        return 0, []

    def test_run_fails_cleanly_when_isolated_tmpdir_cannot_be_removed(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            (package / "COMMIT").write_text("a" * 40, encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            cases = [{
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
                "input_sha256": hashlib.sha256(b"test").hexdigest(),
                "fixtures": self.run_fixtures(),
            }]
            scratch = None

            def locked_run(*args, **kwargs):
                nonlocal scratch
                scratch = Path(kwargs["env"]["TMPDIR"])
                return self.fake_run(*args, **kwargs)

            with (
                patch.object(diagnostics, "plan", return_value=cases),
                patch.object(diagnostics, "_write_stage"),
                patch.object(diagnostics, "verify", return_value=1),
                patch.object(diagnostics, "_run_test", side_effect=locked_run),
                patch.object(diagnostics.shutil, "rmtree", side_effect=OSError("locked")),
            ):
                with self.assertRaisesRegex(ValueError, "清理失败"):
                    diagnostics.run(root, "linux", "a" * 40)
            self.assertIsNotNone(scratch)
            self.addCleanup(shutil.rmtree, scratch, True)

    def test_run_rejects_stale_commit_or_mismatched_fixture_digest(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            commit = package / "COMMIT"
            commit.write_text("a" * 40, encoding="utf8")
            tests = root / "tests-linux"
            tests.mkdir()
            (tests / "isolation").write_bytes(b"test")
            row = {
                "schema_version": 1,
                "case_id": "M9-03.07/isolation/compile_failure_stays_local/linux",
                "target": "isolation",
                "expected": "compile_failure_stays_local",
                "attachment": "isolation-compile_failure_stays_local.log",
                "input_sha256": hashlib.sha256(b"test").hexdigest(),
                "fixtures": self.run_fixtures(),
            }
            with patch.object(diagnostics, "verify", return_value=1), \
                    patch.object(diagnostics, "_run_test") as run:
                commit.write_text("b" * 40, encoding="utf8")
                with patch.object(diagnostics, "plan", return_value=[row]):
                    with self.assertRaises(ValueError):
                        diagnostics.run(root, "linux", "a" * 40)
                commit.write_text("a" * 40, encoding="utf8")
                stale = dict(row, input_sha256="0" * 64)
                with patch.object(diagnostics, "plan", return_value=[stale]):
                    with self.assertRaises(ValueError):
                        diagnostics.run(root, "linux", "a" * 40)
                run.assert_not_called()

    def test_run_rejects_tampered_package_fixture_before_execution(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-run-test-") as folder:
            root = Path(folder)
            package = root / "linux"
            package.mkdir()
            (package / "SHA256SUMS").write_text("manifest", encoding="utf8")
            (package / "COMMIT").write_text("a" * 40, encoding="utf8")
            skill = package / "skills" / "openape-session" / "SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text("tampered\n", encoding="utf8")
            guide = next(
                case for case in diagnostics.load_manifest()["cases"]
                if case["target"] == diagnostics.GUIDE
            )
            row = {"target": diagnostics.GUIDE, "fixtures": guide["fixtures"]}
            with patch.object(diagnostics, "plan", return_value=[row]), \
                    patch.object(diagnostics, "_run_test") as run:
                with self.assertRaisesRegex(ValueError, "候选包夹具摘要"):
                    diagnostics.run(root, "linux", "a" * 40)
            run.assert_not_called()


class GuideTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-guide-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.package = self.root / "linux"
        (self.package / "skills" / "openape-session").mkdir(parents=True)
        self.skill = self.package / "skills" / "openape-session" / "SKILL.md"
        self.guide_text = (ROOT / "crates" / "cli" / "SKILL.md").read_text(encoding="utf8")
        self.skill.write_text(self.guide_text, encoding="utf8")
        (self.package / "openape").write_bytes(b"cli")
        self.commands = diagnostics.guide_commands(self.guide_text)

    def test_guide_commands_reject_missing_malformed_duplicate_and_misordered(self):
        self.assertEqual(len(diagnostics.guide_commands(self.guide_text)), 9)
        cases = {
            "missing": "\n".join(self.commands[:-1]),
            "extra": "\n".join([*self.commands, self.commands[-1]]),
            "malformed": "\n".join(["{broken", *self.commands[1:]]),
            "wrong_id": "\n".join([self.commands[0].replace('"request_id":1', '"request_id":2'),
                                   *self.commands[1:]]),
            "duplicate": "\n".join([self.commands[0], self.commands[0], *self.commands[2:]]),
            "wrong_order": "\n".join([self.commands[1], self.commands[0], *self.commands[2:]]),
        }
        for name, text in cases.items():
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    diagnostics.guide_commands(text)

    def test_discover_guide_checks_help_and_cli_output_without_connection(self):
        calls = []

        def fake_run(args, **kwargs):
            argv = [str(part) for part in args]
            calls.append((argv, kwargs))
            if argv[1:] == ["--help"]:
                return SimpleNamespace(returncode=0, stdout=(
                    "Commands:\n  session  独占调试会话。用 session --guide 查看操作示例。\n"))
            if argv[1:] == ["session", "--help"]:
                return SimpleNamespace(returncode=0, stdout="      --guide  显示随包操作指引，无需连接。\n")
            if argv[1:] == ["--via-daemon=http://127.0.0.1:9", "session", "--guide"]:
                return SimpleNamespace(returncode=0, stdout=self.guide_text)
            raise AssertionError(f"意外调用 {argv}")

        with patch.object(diagnostics.subprocess, "run", side_effect=fake_run):
            commands = diagnostics.discover_guide(self.package, "linux", "127.0.0.1:9")
        self.assertEqual(commands, self.commands)
        self.assertEqual(len(calls), 3)
        self.assertTrue(all(kwargs["env"]["COLUMNS"] == "200" for _, kwargs in calls))

    def test_discover_guide_rejects_unavailable_help_or_mismatched_guide(self):
        good = {
            "help": "Commands:\n  session  独占调试会话。用 session --guide 查看操作示例。\n",
            "session": "      --guide  显示随包操作指引，无需连接。\n",
            "guide": self.guide_text,
        }

        for mode in ("top_help", "session_help", "mismatch", "exit_code", "symlink"):
            with self.subTest(mode=mode):
                outputs = dict(good)
                returncode = 0
                if mode == "top_help":
                    outputs["help"] = "Commands:\n  session  独占调试会话。\n"
                elif mode == "session_help":
                    outputs["session"] = "      --actor <ACTOR>  审计署名。\n"
                elif mode == "mismatch":
                    outputs["guide"] = self.guide_text + "\n伪造\n"
                elif mode == "exit_code":
                    returncode = 1
                elif mode == "symlink":
                    other = self.root / "other-guide.md"
                    other.write_text(self.guide_text, encoding="utf8")
                    self.skill.unlink()
                    try:
                        os.symlink(other, self.skill)
                    except (AttributeError, NotImplementedError, OSError):
                        continue

                def fake_run(args, **kwargs):
                    argv = [str(part) for part in args]
                    if argv[1:] == ["--help"]:
                        return SimpleNamespace(returncode=0, stdout=outputs["help"])
                    if argv[1:] == ["session", "--help"]:
                        return SimpleNamespace(returncode=0, stdout=outputs["session"])
                    return SimpleNamespace(returncode=returncode, stdout=outputs["guide"])

                with patch.object(diagnostics.subprocess, "run", side_effect=fake_run):
                    with self.assertRaises(ValueError):
                        diagnostics.discover_guide(self.package, "linux", "127.0.0.1:9")
                if mode == "symlink":
                    self.skill.unlink()
                    self.skill.write_text(self.guide_text, encoding="utf8")

    def test_guide_executes_discovered_commands_and_reacquires(self):
        class FakeSocket:
            def settimeout(self, seconds):
                pass

            def connect_ex(self, address):
                import errno
                return errno.ECONNREFUSED

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def bind(self, address):
                pass

            def getsockname(self):
                return ("127.0.0.1", 43210)

        class FakeProcess:
            stopped = False

            def poll(self):
                return 0 if self.stopped else None

            def terminate(self):
                self.stopped = True

            def wait(self, timeout=None):
                self.stopped = True
                return 0

        discovered = []
        sessions = []

        def fake_discover(package, platform, address):
            discovered.append((package, platform, address))
            return self.commands

        def fake_run(args, **kwargs):
            lines = [line for line in kwargs["input"].splitlines() if line]
            sessions.append(lines)
            if len(lines) == 9:
                output = [json.dumps(row, sort_keys=True) for row in receipts()]
            else:
                output = [
                    json.dumps({"request_id": 1, "status": "ok", "result": {"config_revision": 2}}),
                    json.dumps({"request_id": 9, "status": "ok", "result": "exit"}),
                ]
            return SimpleNamespace(returncode=0, stdout="\n".join(output) + "\n")

        with (
            patch.object(diagnostics, "_lock_fault_drill", return_value=(0, 1, 1)),
            patch.object(diagnostics, "_udp_fault_drill", return_value=diagnostics.SUMMARY["udp_fault"]),
            patch.object(diagnostics, "guide_write_drill") as drill,
            patch.object(diagnostics, "discover_guide", side_effect=fake_discover),
            patch.object(diagnostics.socket, "socket", FakeSocket),
            patch.object(diagnostics.socket, "create_connection", lambda *args, **kwargs: FakeSocket()),
            patch.object(diagnostics.subprocess, "Popen", return_value=FakeProcess()),
            patch.object(diagnostics.subprocess, "run", side_effect=fake_run),
        ):
            drill.return_value = (0, 1, 0, TRACE)
            payload, receipt = diagnostics.guide(self.package, "linux", "openaped")

        drill.assert_called_once_with(self.package, "linux", "openaped")
        self.assertEqual(json.loads(payload), dict(diagnostics.SUMMARY, deliveries=TRACE))
        self.assertEqual(receipt, diagnostics.cleanup_receipt(diagnostics.GUIDE_SCOPE, 0, descendants=None, locks=1, listeners=3))
        self.assertEqual(discovered, [(self.package, "linux", "127.0.0.1:43210")])
        self.assertEqual(sessions, [self.commands, [self.commands[0], self.commands[-1]]])

    def test_stop_process_rejects_process_that_never_exits(self):
        class StuckProcess:
            def __init__(self):
                self.terminated = False
                self.killed = False

            def poll(self):
                return None

            def terminate(self):
                self.terminated = True

            def kill(self):
                self.killed = True

            def wait(self, timeout=None):
                raise diagnostics.subprocess.TimeoutExpired("stuck", timeout or 0)

        process = StuckProcess()
        with self.assertRaisesRegex(ValueError, "无法终止"):
            diagnostics._stop_process(process, "诊断服务")
        self.assertTrue(process.terminated)
        self.assertTrue(process.killed)


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        tmp = ROOT / "tmp"
        tmp.mkdir(exist_ok=True)
        folder = tempfile.TemporaryDirectory(dir=tmp, prefix="diagnostics-evidence-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.platform = "linux"
        self.commit = "a" * 40
        self.package_hash = "f" * 64
        tests = self.root / "tests-linux"
        tests.mkdir()
        (tests / "build.json").write_text(
            json.dumps(dict(commit=self.commit, platform=self.platform)), encoding="utf8")
        for target in diagnostics.TARGETS:
            (tests / diagnostics.executable(self.platform, target)).write_bytes(target.encode())
        self.cases = diagnostics.plan(self.root, self.platform, self.commit, self.package_hash)
        self.directory = self.root / "diagnostics-linux"
        self.directory.mkdir()
        self.plan_text = json.dumps(self.cases)
        (self.directory / "plan.json").write_text(self.plan_text, encoding="utf8")
        rows = copy.deepcopy(self.cases)
        attachments = {}
        for row in rows:
            path = self.directory / row["attachment"]
            if row["target"] == diagnostics.GUIDE:
                log = json.dumps(dict(diagnostics.SUMMARY, deliveries=TRACE), sort_keys=True)
                path.write_bytes(log.encode())
            else:
                lines = ["running 1 test", f"test {row['expected']} ... ok"]
                if row["expected"] in diagnostics.RECOVERY:
                    observed = diagnostics.RECOVERY[row["expected"]]
                    lines.append("OPENAPE_RECOVERY " + json.dumps(observed))
                lines.append(
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
                    "0 filtered out; finished in 0.00s"
                )
                log = "\n".join(lines) + "\n"
                path.write_text(log, encoding="utf8")
            row["observed"] = diagnostics.observed_evidence(row, log)
            guide = row["target"] == diagnostics.GUIDE
            ports = [43123] if row["target"] == "runtime_e2e" else []
            row["cleanup_receipt"] = diagnostics.cleanup_receipt(
                diagnostics.GUIDE_SCOPE if guide else diagnostics.TEST_SCOPE,
                0, descendants=None if guide else 0, locks=int(guide),
                listeners=3 if guide else len(ports), ports=None if guide else ports,
            )
            if not guide:
                with path.open("ab") as output:
                    output.write((diagnostics.resource_record(row["cleanup_receipt"]) + "\n").encode())
            row.update(status="passed", elapsed=1, exit_code=0, sha256=self.sha256(path))
            row["cleanup_receipt"].update(case_id=row["case_id"], attachment_sha256=row["sha256"])
            attachments[row["attachment"]] = path.read_bytes()
        for stage in ("software", "combined"):
            diagnostics._write_stage(self.directory, rows, stage)
            name = stage + ".json"
            attachments[name] = (self.directory / name).read_bytes()
        self.results_text = json.dumps(rows)
        self.attachments = attachments
        (self.directory / "results.json").write_text(self.results_text, encoding="utf8")

    @staticmethod
    def sha256(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def restore(self):
        if self.directory.exists():
            shutil.rmtree(self.directory)
        self.directory.mkdir()
        (self.directory / "plan.json").write_text(self.plan_text, encoding="utf8")
        for name, data in self.attachments.items():
            (self.directory / name).write_bytes(data)
        (self.directory / "results.json").write_text(self.results_text, encoding="utf8")

    def rows(self):
        return json.loads(self.results_text)

    def write_results(self, rows):
        (self.directory / "results.json").write_text(json.dumps(rows), encoding="utf8")

    def write_plan(self, rows):
        (self.directory / "plan.json").write_text(json.dumps(rows), encoding="utf8")

    def verify(self, package_hash=None):
        return diagnostics.verify(
            self.root,
            self.platform,
            self.commit,
            self.package_hash if package_hash is None else package_hash,
        )

    def row_index(self, target, expected):
        return next(
            index for index, row in enumerate(self.cases)
            if row["target"] == target and row["expected"] == expected
        )

    def test_slow_consumer_gap_must_account_for_every_delivery(self):
        row = next(row for row in self.rows() if row["target"] == diagnostics.GUIDE)
        for trace in (None, [], TRACE[:-1], TRACE[1:], [TRACE[0], *TRACE[2:]],
                      [TRACE[0], [2, "slow_consumer", 0], *TRACE[2:]],
                      [TRACE[0], [2, "slow_consumer", 8], *TRACE[2:]],
                      [TRACE[0], [2, "upstream", 7], *TRACE[2:]],
                      [[True, "dto", 0], *TRACE[1:]], [*TRACE, [11, "slow_consumer", 1]]):
            with self.subTest(trace=trace), self.assertRaises(ValueError):
                diagnostics.observed_evidence(
                    row, json.dumps(dict(diagnostics.SUMMARY, deliveries=trace), sort_keys=True))
        multi = [*TRACE, [11, "slow_consumer", 2], [13, "dto", 0], [14, "dto", 0]]
        self.assertEqual(diagnostics._check_backlog(multi), diagnostics.SUMMARY["backlog"])

    def test_independent_dto_and_gap_wire_decoder(self):
        dto = bytes.fromhex("080160018a010412020102")
        gap = bytes.fromhex("080160029a01110a0d") + b"slow_consumer" + bytes.fromhex("1007")
        self.assertEqual(diagnostics._delivery(dto), TRACE[0])
        self.assertEqual(diagnostics._delivery(gap), TRACE[1])
        for packet in (dto[:-1], gap[:-1], gap + b"\\x60\\x03", gap[:-1] + b"\\x00",
                       gap.replace(b"slow_consumer", b"fast_consumer"), b"\\x80" * 12):
            with self.subTest(packet=packet), self.assertRaises(ValueError):
                diagnostics._delivery(packet)

    def test_stage_boundaries_and_tamper_detection(self):
        rows = self.rows()
        software = diagnostics.stage_summary(rows, "software")
        combined = diagnostics.stage_summary(rows, "combined")
        self.assertEqual(software["passed"], len(rows) - 2)
        self.assertEqual(software["recovery_links"], {})
        self.assertEqual(combined["passed"], len(rows))
        self.assertEqual(set(combined["recovery_links"]), {"virtual-bus", "udp-sim-ecu"})
        ids = {r["case_id"] for r in software["cases"]}
        self.assertTrue(ids.isdisjoint(combined["recovery_links"].values()))
        partial = [r for r in rows if "recovery" not in r]
        self.assertEqual(diagnostics.stage_summary(partial, "software"), software)
        with self.assertRaisesRegex(ValueError, "双模拟"):
            diagnostics.stage_summary(partial, "combined")
        with self.assertRaisesRegex(ValueError, "用例重复"):
            diagnostics.stage_summary(rows + rows[:1], "software")
        for name, report in (("software", software), ("combined", combined)):
            self.restore()
            (self.directory / (name + ".json")).unlink()
            with self.assertRaisesRegex(ValueError, "阶段汇总缺失"):
                self.verify()
            for key, value in (("schema_version", True), ("cases", report["cases"][:-1]),
                               ("platform", "windows"), ("passed", 0), ("stage", "other")):
                with self.subTest(name=name, key=key):
                    self.restore()
                    path = self.directory / (name + ".json")
                    path.write_text(json.dumps({**report, key: value}), encoding="utf8")
                    with self.assertRaisesRegex(ValueError, "阶段汇总"):
                        self.verify()

    def test_accepts_complete_evidence(self):
        self.assertEqual(self.verify(), len(self.cases))
        rows = self.rows()
        self.assertTrue(all("observed" in row for row in rows))
        self.assertTrue(all("cleanup_receipt" in row for row in rows))
        for row in rows:
            if row["expected"] in diagnostics.RECOVERY:
                self.assertEqual(row["observed"], diagnostics.RECOVERY[row["expected"]])
            elif row["target"] == diagnostics.GUIDE:
                self.assertEqual(row["observed"]["scope"], diagnostics.GUIDE_SCOPE)
            else:
                self.assertEqual(row["observed"]["scope"], diagnostics.TEST_SCOPE)
                self.assertEqual(row["observed"]["passed"], 1)
                self.assertEqual(row["observed"]["failed"], 0)
                self.assertEqual(row["observed"]["ignored"], 0)

    def test_observed_tracks_actual_output_not_fixed_values(self):
        self.restore()
        rows = self.rows()
        row = next(row for row in rows
                   if row["expected"] not in diagnostics.RECOVERY
                   and row["target"] != diagnostics.GUIDE)
        path = self.directory / row["attachment"]
        text = path.read_text(encoding="utf8").replace(
            "0 filtered out; finished in 0.00s",
            "7 filtered out; finished in 1.25s",
        )
        path.write_text(text, encoding="utf8")
        row["observed"] = diagnostics.observed_evidence(row, text)
        self.assertEqual(row["observed"]["filtered_out"], 7)
        self.assertEqual(row["observed"]["finished_s"], 1.25)
        row["sha256"] = self.sha256(path)
        row["cleanup_receipt"]["attachment_sha256"] = row["sha256"]
        self.write_results(rows)
        with self.assertRaisesRegex(ValueError, "阶段汇总"):
            self.verify()
        for stage in ("software", "combined"):
            (self.directory / (stage + ".json")).unlink()
            diagnostics._write_stage(self.directory, rows, stage)
        self.assertEqual(self.verify(), len(self.cases))

    def test_runtime_requires_unique_observed_ports_and_guide_requires_real_lock(self):
        for ports in (None, [], [True], [0], [65536], [43000, 43000], [43001, 43000]):
            with self.subTest(ports=ports):
                rows = self.rows()
                receipt = next(row for row in rows if row["target"] == "runtime_e2e")["cleanup_receipt"]
                receipt.update(listeners_closed=len(ports or []), sampled_tcp_listeners=ports)
                self.write_results(rows)
                with self.assertRaisesRegex(ValueError, "监听端口"):
                    self.verify()
        rows = self.rows()
        guide = next(row for row in rows if row["target"] == diagnostics.GUIDE)
        guide["cleanup_receipt"]["device_locks_reacquired"] = 0
        self.write_results(rows)
        with self.assertRaisesRegex(ValueError, "指南监听"):
            self.verify()

    def test_rejects_udp_fault_evidence_with_unexpected_epoch_or_missing_retry(self):
        row = next(row for row in self.rows() if row["target"] == diagnostics.GUIDE)
        for field, value in (("epochs", [0, 1, 2]), ("blackhole_attempts", 1),
                             ("recovery_attempts", 3), ("udp_rebound", False),
                             ("config_restored", False), ("disconnected", False)):
            with self.subTest(field=field):
                summary = copy.deepcopy(diagnostics.SUMMARY)
                summary["deliveries"] = TRACE
                summary["udp_fault"][field] = value
                with self.assertRaisesRegex(ValueError, "随包指南摘要"):
                    diagnostics.observed_evidence(row, json.dumps(summary, sort_keys=True))

    def test_resource_evidence_is_bound_to_log_and_rejects_unplanned_files(self):
        rows = self.rows()
        row = next(row for row in rows if row["target"] == "runtime_e2e")
        row["cleanup_receipt"]["sampled_tcp_listeners"] = [43124]
        self.write_results(rows)
        with self.assertRaisesRegex(ValueError, "资源复核记录"):
            self.verify()
        self.restore()
        (self.directory / "orphan.log").write_bytes(b"extra")
        with self.assertRaisesRegex(ValueError, "未登记"):
            self.verify()

    def test_rejects_swapped_cleanup_receipts(self):
        self.restore()
        rows = self.rows()
        rows[0]["cleanup_receipt"] = rows[1]["cleanup_receipt"]
        self.write_results(rows)
        with self.assertRaisesRegex(ValueError, "清理回执与用例或附件不匹配"):
            self.verify()

    def test_accepts_runner_removed_entry_count_in_cleanup_receipt(self):
        self.restore()
        rows = self.rows()
        rows[0]["cleanup_receipt"]["entries_removed"] = 3
        self.write_results(rows)
        self.assertEqual(self.verify(), len(self.cases))

    def test_rejects_missing_or_tampered_observed(self):
        for label, select in (
            ("test", lambda row: row["target"] != diagnostics.GUIDE
             and row["expected"] not in diagnostics.RECOVERY),
            ("recovery", lambda row: row["expected"] in diagnostics.RECOVERY),
            ("guide", lambda row: row["target"] == diagnostics.GUIDE),
        ):
            with self.subTest(label=f"missing_{label}_observed"):
                self.restore()
                rows = self.rows()
                row = next(row for row in rows if select(row))
                del row["observed"]
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        for label, mutate in (
            ("wrong_scope", lambda observed: observed.__setitem__("scope", "forged")),
            ("wrong_filtered_out",
             lambda observed: observed.__setitem__("filtered_out", observed["filtered_out"] + 1)),
            ("wrong_passed", lambda observed: observed.__setitem__("passed", 2)),
            ("extra_field", lambda observed: observed.__setitem__("forged", True)),
            ("missing_field", lambda observed: observed.pop("finished_s")),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = next(row for row in rows
                           if row["expected"] not in diagnostics.RECOVERY
                           and row["target"] != diagnostics.GUIDE)
                mutate(row["observed"])
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        for label, select, mutate in (
            ("forged_recovery", lambda row: row["expected"] in diagnostics.RECOVERY,
             lambda observed: observed.__setitem__("restored", "forged")),
            ("missing_recovery", lambda row: row["expected"] in diagnostics.RECOVERY,
             lambda observed: observed.pop("before")),
            ("forged_guide", lambda row: row["target"] == diagnostics.GUIDE,
             lambda observed: observed.__setitem__("reacquired", False)),
            ("missing_guide_scope", lambda row: row["target"] == diagnostics.GUIDE,
             lambda observed: observed.pop("scope")),
            ("bool_as_int_guide", lambda row: row["target"] == diagnostics.GUIDE,
             lambda observed: observed.__setitem__("reacquired", 1)),
            ("int_as_float_guide", lambda row: row["target"] == diagnostics.GUIDE,
             lambda observed: observed.__setitem__(
                 "request_ids", [float(observed["request_ids"][0]),
                                 *observed["request_ids"][1:]])),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = next(row for row in rows if select(row))
                mutate(row["observed"])
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

    def test_rejects_missing_or_tampered_cleanup_receipts(self):
        for label, select in (
            ("test", lambda row: row["target"] != diagnostics.GUIDE),
            ("guide", lambda row: row["target"] == diagnostics.GUIDE),
        ):
            with self.subTest(label=f"missing_{label}_receipt"):
                self.restore()
                rows = self.rows()
                row = next(row for row in rows if select(row))
                del row["cleanup_receipt"]
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        for label, mutate in (
            ("fake_lock_count", lambda receipt: receipt.__setitem__("device_locks_reacquired", True)),
            ("missing_observation", lambda receipt: receipt.__setitem__("observed_descendants", None)),
            ("wrong_process_scope", lambda receipt: receipt.__setitem__("process_scope", "guide-children")),
            ("unobserved_port", lambda receipt: receipt.__setitem__("listeners_closed", 1)),
            ("false_isolated", lambda receipt: receipt.__setitem__("isolated_tmpdir", False)),
            ("false_removed", lambda receipt: receipt.__setitem__("removed", False)),
            ("false_absent", lambda receipt: receipt.__setitem__("absent", False)),
            ("false_process_exited", lambda receipt: receipt.__setitem__("process_exited", False)),
            ("int_process_exited", lambda receipt: receipt.__setitem__("process_exited", 1)),
            ("string_process_exited",
             lambda receipt: receipt.__setitem__("process_exited", "true")),
            ("missing_process_exited", lambda receipt: receipt.pop("process_exited")),
            ("negative_entries", lambda receipt: receipt.__setitem__("entries_removed", -1)),
            ("bool_entries", lambda receipt: receipt.__setitem__("entries_removed", True)),
            ("string_entries", lambda receipt: receipt.__setitem__("entries_removed", "0")),
            ("nonzero_exit", lambda receipt: receipt.__setitem__("exit_code", 1)),
            ("wrong_scope", lambda receipt: receipt.__setitem__(
                "scope", diagnostics.GUIDE_SCOPE
                if receipt["scope"] == diagnostics.TEST_SCOPE else diagnostics.TEST_SCOPE)),
            ("missing_key", lambda receipt: receipt.pop("removed")),
            ("extra_key", lambda receipt: receipt.__setitem__("forged", True)),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = next(row for row in rows if row["target"] != diagnostics.GUIDE)
                mutate(row["cleanup_receipt"])
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="guide_wrong_scope"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            row["cleanup_receipt"]["scope"] = diagnostics.TEST_SCOPE
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

    def test_rejects_missing_plan_results_rows_and_attachments(self):
        for label in ("results_file", "plan_file", "attachment", "guide_attachment"):
            with self.subTest(label=label):
                self.restore()
                if label == "results_file":
                    (self.directory / "results.json").unlink()
                elif label == "plan_file":
                    (self.directory / "plan.json").unlink()
                elif label == "attachment":
                    (self.directory / self.cases[0]["attachment"]).unlink()
                else:
                    guide = next(row for row in self.cases if row["target"] == diagnostics.GUIDE)
                    (self.directory / guide["attachment"]).unlink()
                with self.assertRaises((OSError, ValueError)):
                    self.verify()

        for label in ("result_row", "extra_row", "plan_row"):
            with self.subTest(label=label):
                self.restore()
                if label == "result_row":
                    self.write_results(self.rows()[:-1])
                elif label == "extra_row":
                    self.write_results([*self.rows(), self.rows()[-1]])
                else:
                    self.write_plan(self.cases[:-1])
                with self.assertRaises(ValueError):
                    self.verify()

    def test_rejects_invalid_schema_types_duplicate_keys_and_empty_attachments(self):
        replacements = (
            ("plan_bool_schema", "plan.json",
             '"schema_version": 1', '"schema_version": true', "schema_version"),
            ("results_float_schema", "results.json",
             '"schema_version": 1', '"schema_version": 1.0', "schema_version"),
            ("plan_duplicate_key", "plan.json",
             '"schema_version": 1',
             '"schema_version": 1, "schema_version": 1', "重复键"),
            ("results_duplicate_key", "results.json",
             '"schema_version": 1',
             '"schema_version": 1, "schema_version": 1', "重复键"),
        )
        for label, name, old, new, message in replacements:
            with self.subTest(label=label):
                self.restore()
                path = self.directory / name
                text = path.read_text(encoding="utf8")
                self.assertIn(old, text)
                path.write_text(text.replace(old, new, 1), encoding="utf8")
                with self.assertRaisesRegex(ValueError, message):
                    self.verify()

        with self.subTest(label="empty_attachment"):
            self.restore()
            path = self.directory / self.cases[0]["attachment"]
            path.write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "附件为空"):
                self.verify()

    def test_rejects_manifest_missing_and_extra_cases_in_plan_and_results(self):
        manifest = copy.deepcopy(diagnostics.load_manifest())
        missing = copy.deepcopy(manifest)
        missing["cases"] = [
            case for case in missing["cases"]
            if case["test"] != "missing_file_is_not_found"
        ]
        sync_manifest_counts(missing)
        missing_path = self.root / "missing-manifest.json"
        missing_path.write_text(json.dumps(missing), encoding="utf8")
        with patch.object(diagnostics, "MANIFEST_PATH", missing_path):
            with self.assertRaises(ValueError):
                self.verify()

        extra = copy.deepcopy(manifest)
        added = copy.deepcopy(extra["cases"][1])
        added["test"] = "extra_manifest_case"
        extra["cases"].append(added)
        sync_manifest_counts(extra)
        extra_path = self.root / "extra-manifest.json"
        extra_path.write_text(json.dumps(extra), encoding="utf8")
        with patch.object(diagnostics, "MANIFEST_PATH", extra_path):
            with self.assertRaises(ValueError):
                self.verify()

    def test_rejects_tampered_package_fixtures(self):
        package = self.root / self.platform
        package.mkdir()
        manifest = diagnostics.load_manifest()
        for source, destination in manifest["package_paths"].items():
            target = package.joinpath(*destination.split("/"))
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((ROOT / source).read_bytes())
        tampered = package / "demo" / "test.elf"
        tampered.write_bytes(tampered.read_bytes() + b"\x00")
        with self.assertRaisesRegex(ValueError, "候选包夹具摘要"):
            self.verify()

    def test_rejects_cross_package_commit_platform_and_fixture_mismatches(self):
        self.restore()
        with self.assertRaises(ValueError):
            self.verify(package_hash="e" * 64)
        with self.assertRaises(ValueError):
            diagnostics.verify(self.root, self.platform, "b" * 40, self.package_hash)

        build = self.root / "tests-linux" / "build.json"
        original_build = build.read_bytes()
        build.write_text(json.dumps(dict(commit=self.commit, platform="windows")), encoding="utf8")
        with self.assertRaises(ValueError):
            self.verify()
        build.write_bytes(original_build)

        binary = self.root / "tests-linux" / diagnostics.executable(self.platform, "demo")
        original_binary = binary.read_bytes()
        other = self.root / "tests-linux" / diagnostics.executable(self.platform, "transaction")
        binary.write_bytes(other.read_bytes())
        with self.assertRaises(ValueError):
            self.verify()
        binary.write_bytes(original_binary)

        mutations = {
            "commit": "b" * 40,
            "platform": "windows",
            "target": "demo",
            "expected": "forged_test",
            "input_sha256": "0" * 64,
            "manifest_sha256": "1" * 64,
            "scope": "M10-HW",
            "step": "M10-HW.01",
            "layer": "package",
            "simulation": "vendor",
            "fixtures": [],
            "fixture_sha256": "0" * 64,
            "injection": "forged",
            "expectation": {"verdict": "passed", "outcome": "forged"},
            "forbidden_side_effects": ["forged"],
            "cleanup": ["forged"],
            "attachment": "other.log",
            "case_id": "M9/demo/forged/linux",
        }
        for field, value in mutations.items():
            with self.subTest(field=field):
                self.restore()
                rows = self.rows()
                self.assertNotEqual(rows[0][field], value)
                rows[0][field] = value
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="guide_digest"):
            self.restore()
            rows = self.rows()
            guide = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            guide["input_sha256"] = "0" * 64
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="swapped_rows"):
            self.restore()
            rows = self.rows()
            rows[0], rows[1] = rows[1], rows[0]
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="swapped_attachments"):
            self.restore()
            rows = self.rows()
            first, second = rows[0], rows[1]
            first_path = self.directory / first["attachment"]
            second_path = self.directory / second["attachment"]
            first_data, second_data = first_path.read_bytes(), second_path.read_bytes()
            first_path.write_bytes(second_data)
            second_path.write_bytes(first_data)
            first["sha256"] = self.sha256(first_path)
            second["sha256"] = self.sha256(second_path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

    def test_rejects_duplicate_rows_lines_and_markers(self):
        with self.subTest(label="duplicate_row"):
            self.restore()
            rows = self.rows()
            rows[1] = rows[0]
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="duplicate_plan_row"):
            self.restore()
            self.write_plan([self.cases[0], *self.cases])
            with self.assertRaises(ValueError):
                self.verify()

        cases = {
            "duplicate_test": lambda text, expected: text.replace(
                f"test {expected} ... ok\n", f"test {expected} ... ok\ntest {expected} ... ok\n"),
            "duplicate_result": lambda text, expected: text + (
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"),
            "duplicate_running": lambda text, expected: text.replace(
                "running 1 test\n", "running 1 test\nrunning 1 test\n"),
            "extra_test": lambda text, expected: text.replace(
                "running 1 test\n", "running 1 test\ntest other ... ok\n"),
        }
        for label, mutate in cases.items():
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = rows[0]
                path = self.directory / row["attachment"]
                path.write_text(mutate(path.read_text(encoding="utf8"), row["expected"]), encoding="utf8")
                row["sha256"] = self.sha256(path)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="duplicate_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] in diagnostics.RECOVERY)
            path = self.directory / row["attachment"]
            marker = next(
                line for line in path.read_text(encoding="utf8").splitlines()
                if line.startswith("OPENAPE_RECOVERY ")
            )
            path.write_text(
                path.read_text(encoding="utf8").replace(marker, marker + "\n" + marker),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="duplicate_recovery_key"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] in diagnostics.RECOVERY)
            path = self.directory / row["attachment"]
            text = path.read_text(encoding="utf8")
            marker = next(
                line for line in text.splitlines()
                if line.startswith("OPENAPE_RECOVERY ")
            )
            measured = json.loads(marker[len("OPENAPE_RECOVERY "):])
            key = next(iter(measured))
            duplicate = (
                marker[:-1] + ","
                + json.dumps(key, ensure_ascii=False)
                + ":" + json.dumps(measured[key], ensure_ascii=False)
                + "}"
            )
            path.write_text(text.replace(marker, duplicate), encoding="utf8")
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaisesRegex(ValueError, "重复键"):
                self.verify()

    def test_rejects_skipped_ignored_and_nonfinite_results(self):
        with self.subTest(label="ignored_log"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                "running 1 test\n"
                f"test {row['expected']} ... ignored\n"
                "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n",
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="result_line_ignored"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    "1 passed; 0 failed; 0 ignored", "1 passed; 0 failed; 1 ignored"),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        for label, finished in (
            ("log_timeout", "999.00s"),
            ("log_nonfinite", "9" * 400 + ".00s"),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = rows[0]
                path = self.directory / row["attachment"]
                path.write_text(
                    path.read_text(encoding="utf8").replace(
                        "finished in 0.00s", f"finished in {finished}"),
                    encoding="utf8",
                )
                row["sha256"] = self.sha256(path)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        for field, value in (
            ("status", "skipped"), ("exit_code", 1), ("elapsed", -1),
            ("elapsed", True), ("elapsed", float("nan")), ("elapsed", "1"),
            ("elapsed", float("inf")), ("elapsed", 10 ** 400),
            ("elapsed", diagnostics.CASE_TIMEOUT_SECONDS
             + diagnostics.ELAPSED_GRACE_SECONDS + 1),
        ):
            with self.subTest(field=field, value=value):
                self.restore()
                rows = self.rows()
                rows[0][field] = value
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="guide_elapsed_timeout"):
            self.restore()
            rows = self.rows()
            guide = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            guide["elapsed"] = diagnostics.GUIDE_TIMEOUT_SECONDS + 1
            self.write_results(rows)
            with self.assertRaisesRegex(ValueError, "诊断用例超时"):
                self.verify()

    def test_rejects_forged_logs_recovery_guides_and_attachments(self):
        with self.subTest(label="wrong_test_name"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    f"test {row['expected']} ... ok", "test forged_test ... ok"),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        for label, replacement in (
            ("missing_running_header", ("running 1 test\n", "")),
            ("result_count", ("1 passed; 0 failed", "2 passed; 0 failed")),
            ("trailing_result_text", ("0 filtered out", "0 filtered out; forged")),
        ):
            with self.subTest(label=label):
                self.restore()
                rows = self.rows()
                row = rows[0]
                path = self.directory / row["attachment"]
                path.write_text(
                    path.read_text(encoding="utf8").replace(*replacement),
                    encoding="utf8",
                )
                row["sha256"] = self.sha256(path)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="forged_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] in diagnostics.RECOVERY)
            path = self.directory / row["attachment"]
            observed = dict(row["observed"])
            observed["restored"] = not observed["restored"]
            lines = [
                line if not line.startswith("OPENAPE_RECOVERY ")
                else "OPENAPE_RECOVERY " + json.dumps(observed)
                for line in path.read_text(encoding="utf8").splitlines()
            ]
            path.write_text("\n".join(lines) + "\n", encoding="utf8")
            row["observed"] = observed
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="unexpected_recovery"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["expected"] not in diagnostics.RECOVERY
                       and row["target"] != diagnostics.GUIDE)
            path = self.directory / row["attachment"]
            path.write_text(
                path.read_text(encoding="utf8").replace(
                    "test result: ", 'OPENAPE_RECOVERY {"restored":true}\ntest result: '),
                encoding="utf8",
            )
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="extra_field"):
            self.restore()
            rows = self.rows()
            rows[0]["forged"] = True
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="forged_sha"):
            self.restore()
            rows = self.rows()
            rows[0]["sha256"] = "0" * 64
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="forged_guide"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            path = self.directory / row["attachment"]
            summary = dict(diagnostics.SUMMARY, deliveries=TRACE, reacquired=False)
            path.write_bytes(json.dumps(summary, sort_keys=True).encode())
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="forged_demo"):
            self.restore()
            rows = self.rows()
            row = next(row for row in rows if row["target"] == diagnostics.GUIDE)
            path = self.directory / row["attachment"]
            summary = dict(diagnostics.SUMMARY, deliveries=TRACE, demo_restored=False)
            path.write_bytes(json.dumps(summary, sort_keys=True).encode())
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="non_utf8"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            path.write_bytes(b"\xff\xfe")
            row["sha256"] = self.sha256(path)
            self.write_results(rows)
            with self.assertRaises(ValueError):
                self.verify()

        with self.subTest(label="symlink_attachment"):
            self.restore()
            rows = self.rows()
            row = rows[0]
            path = self.directory / row["attachment"]
            target = self.directory / rows[1]["attachment"]
            path.unlink()
            try:
                os.symlink(target, path)
            except (AttributeError, NotImplementedError, OSError):
                pass
            else:
                row["sha256"] = self.sha256(target)
                self.write_results(rows)
                with self.assertRaises(ValueError):
                    self.verify()

        with self.subTest(label="symlink_results"):
            self.restore()
            results = self.directory / "results.json"
            target = self.directory / "results-copy.json"
            target.write_text(self.results_text, encoding="utf8")
            results.unlink()
            try:
                os.symlink(target, results)
            except (AttributeError, NotImplementedError, OSError):
                pass
            else:
                with self.assertRaises(ValueError):
                    self.verify()


if __name__ == "__main__":
    unittest.main()
