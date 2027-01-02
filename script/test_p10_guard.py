from contextlib import redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import patch

import p10_guard
from p10_guard import compare, violations, check_layout, missing_tests, REQUIRED


class GuardTests(unittest.TestCase):
    def test_increment(self):
        for kind, body in [
            ("size", "run();\n" * 801),
            ("complexity", "fn check(){" + "if ok {}" * 20 + "}"),
            ("typed", "fn bad() -> Result<Vec<u8>,\nString> { todo!() }"),
            ("typed", "type Broken = Result<(), &'static str>;"),
            ("duplicate", "".join(f"let item{i} = compute({i});\n" for i in range(24)) * 2),
        ]:
            with self.subTest(kind=kind):
                current = {"a": body}
                self.assertIn(kind, {x[0] for x in violations({}, current)})
                self.assertFalse(list(violations(current, current)))

    def test_growth_and_moves(self):
        old = "fn check(){" + "if ok {}" * 24 + "}"
        self.assertTrue(list(violations({"a": old}, {"a": old[:-1] + "if ok {}}"})))
        self.assertFalse(list(violations({"a": old}, {"b": old})))
        self.assertFalse(
            list(violations({}, {"a": '// Result<(), String>\nlet text = "Result<(), String>";'}))
        )

    def test_history_limits_and_ordering(self):
        from pathlib import Path
        from p10_guard import check_history

        root = Path(__file__).resolve().parents[1] / "crates/history/src"
        owner = (root / "lib.rs").read_text(encoding="utf8")
        store = (root / "store.rs").read_text(encoding="utf8")
        check_history(owner, store)
        for key, bad in [
            ("channel(256)", "channel(257)"),
            ("LIMIT 32", "LIMIT 33"),
            (" AND task=?2", ""),
            (" AND task=?2", " AND task='a'"),
            ("seq<?1", "seq<=?1"),
            ("ORDER BY seq DESC", "ORDER BY seq ASC"),
            ("'denied','unknown'", "'denied'"),
            ("NEW.step !=", "NEW.step <"),
            ("max_page_count=16384", "max_page_count=99999"),
            ("NEW.step !=", "0 AND NEW.step !="),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_history(owner.replace(key, bad), store.replace(key, bad))

    def test_split_and_real_growth(self):
        body = "".join(f"work_{i}();\n" for i in range(950))
        old = {"mod.rs": body + "other();\n"}
        self.assertFalse(list(violations(old, {"mod/child.rs": body})))
        self.assertTrue(list(violations(old, {"mod.rs": body + "other();\nadded();\n"})))

    def test_only_flat_constant_tables_are_free(self):
        arms = "".join(f'AssistedAction::V{i} {{ .. }} => "key.{i}",\n' for i in range(21))
        arms += "AssistedAction::Read {} => { crate::assist_read::ReadKind::SessionReport.capability() }"
        body = "match self.action {" + arms + "}"

        def complexity(code):
            source = "fn capability(&self) -> &'static str {" + code + "}"
            return any(kind == "complexity" for kind, *_ in violations({}, {"src.rs": source}))

        self.assertFalse(complexity(body))
        self.assertFalse(
            complexity(body.replace("self.action", "self").replace("AssistedAction::", "Self::"))
        )
        for bad in [
            body.replace("V0 { .. }", "V0 { .. } if permitted()"),
            body.replace('"key.0"', 'match x { _ => "key.0" }'),
            body.replace('"key.0"', '{ write(); "key.0" }'),
            body.replace('"key.0"', "other.capability()"),
            body.replace('"key.0"', "ReadKind::Run.execute()"),
            body.replace('"key.0"', 'format!("x")'),
            body.replace("self.action", "select()"),
            "audit();" + body,
            body + "; commit()",
        ]:
            with self.subTest(body=bad[:120]):
                self.assertTrue(complexity(bad))

    def test_typed_error_tracks_function_across_module_split(self):
        source = "fn existing() -> Result<(), String> { todo!() }"
        old = {"src.rs": source}
        moved = {"src/child.rs": source}
        self.assertFalse(list(violations(old, moved)))
        added = {"src.rs": source.replace("existing", "added"), **moved}
        self.assertEqual([v[1] for v in violations(old, added)], ["src.rs:1"])
        self.assertFalse(
            list(violations({}, {"a": "fn good() -> Result<HashMap<u8, String>, Error> { todo!() }"}))
        )

    def test_duplicate_rate_counts_covered_lines_once(self):
        block = "".join(f"item_{i}();\n" for i in range(30))
        original = {"a": block, "b": "// not code\n" + block, "c": "different();\n"}
        report = compare(original, {"a": block, "moved": block})
        self.assertEqual(report["before"]["duplicate_lines"], 60)
        self.assertEqual(report["before"]["duplicate_rate"], 60 / 61)
        self.assertEqual(report["after"]["duplicate_rate"], 1)
        self.assertEqual(report["delta"]["duplicate_lines"], 0)
        self.assertEqual(report["violations"], [])
        report = compare({"a": block}, original)
        self.assertEqual({x[0] for x in report["violations"]}, {"duplicate", "duplicate_rate"})
        self.assertEqual(report["delta"]["duplicate_lines"], 60)

    def test_more_distinct_code_cannot_hide_new_duplicate(self):
        lines = [f"call_{i}();\n" for i in range(200)]
        block = "".join(lines[:24])
        old = {"a": block, "b": block}
        new = {**old, "c": block, "d": "".join(lines[24:])}
        report = compare(old, new)
        self.assertLess(report["delta"]["duplicate_rate"], 0)
        self.assertEqual([item[0] for item in report["violations"]], ["duplicate"])
        self.assertFalse(list(violations({}, {"a": "".join(lines[:23]) * 2})))

    def test_rate_detects_extra_coverage_even_with_identical_window_counts(self):
        lines = [f"step_{i}();\n" for i in range(25)]
        full = "".join(lines)
        old = {"a": full, "b": full, "c": "independent();\n" * 23}
        new = {"a": full, "left": "".join(lines[:24]), "right": "".join(lines[1:])}
        report = compare(old, new)
        self.assertEqual(report["delta"]["code_lines"], 0)
        self.assertEqual(report["delta"]["duplicate_lines"], 23)
        self.assertEqual([item[0] for item in report["violations"]], ["duplicate_rate"])

    def test_complexity_growth_cannot_cancel_across_same_named_functions(self):
        def function(name, n):
            return "fn check() {" + f"{name}();" + "if ok {}" * n + "}"

        old = {"a": function("foo", 26), "b": function("bar", 21)}
        new = {"a": function("foo", 23), "b": function("bar", 24)}
        report = compare(old, new)
        self.assertEqual(report["delta"]["branches"], 0)
        self.assertEqual(report["after"]["over_limit"], 2)
        self.assertEqual(report["after"]["excess_branches"], 9)
        self.assertEqual(report["violations"], [("complexity", "b", "check", 24)])
        crossing = {"a": function("foo", 19), "b": function("bar", 20)}
        prior = {"a": function("foo", 21), "b": function("bar", 18)}
        self.assertEqual(list(violations(prior, crossing)), [("complexity", "b", "check", 20)])
        moved = {"a": old["b"], "b": old["a"]}
        self.assertFalse(list(violations(old, moved)))
        moved["c"] = old["b"]
        self.assertEqual([v[0] for v in violations(old, moved)], ["complexity"])
        self.assertFalse(list(violations({}, {"a": function("foo", 19)})))

    def test_large_move_requires_removed_source_and_single_use(self):
        body = "".join(f"line_{i}();\n" for i in range(920))
        old = {"a.rs": body}
        moved = {"new.rs": body}
        self.assertFalse(list(violations(old, moved)))
        for new in ({**old, **moved}, {**moved, "copy.rs": body},
                    {"new.rs": body + "added();\n"},
                    {**moved, "a/child.rs": "".join(body.splitlines(True)[:810])}):
            self.assertIn("size", {v[0] for v in violations(old, new)})
        part = "".join(body.splitlines(True)[:810])
        errors = list(violations(old, {"a/one.rs": part, "a/two.rs": part}))
        self.assertEqual(sum(v[0] == "size" for v in errors), 1)

    def test_execution_receipts_require_actual_behavior(self):
        output = "\n".join(f"test {name} ... ok" for name in REQUIRED)
        for name in ("desktop_queries_match_approved_stdio_results_errors_permissions_and_audit",
                     "local_session_tools_match_cli_results_permissions_and_redacted_log",
                     "local_script_failures_match_cli_diagnostics_and_session_outcomes",
                     "mcp_session_log_is_bounded",
                     "v1_project_upgrades_without_accepting_corrupt_dependency"):
            self.assertIn(name, REQUIRED)
            for other in ("ok", "FAILED", "ignored"):
                self.assertIn(name, missing_tests(output + f"\ntest {name} ... {other}"))

    def test_history_sql_format_and_decoys(self):
        from pathlib import Path

        root = Path(__file__).resolve().parents[1] / "crates/history/src"
        owner = (root / "lib.rs").read_text(encoding="utf8")
        store = (root / "store.rs").read_text(encoding="utf8")
        p10_guard.check_history(owner, store.replace("SELECT seq,payload,task", "select seq, payload,\n task"))
        for decoy in ('"mpsc::channel(256)"', '/* mpsc::channel(256) */'):
            with self.assertRaises(ValueError):
                p10_guard.check_history(decoy + owner.replace("channel(256)", "channel(257)"), store)

    def test_cli_reports_metrics_and_fails_on_regression(self):
        original = {"a": "fn check() {" + "if ok {}" * 19 + "}"}
        changed = {"a": original["a"][:-1] + "if extra {}}"}
        for current, code in ((original, 0), (changed, 1)):
            with (patch("sys.argv", ["p10_guard.py", "--base", "before"]),
                  patch.object(p10_guard, "git", side_effect=["before", "after"]),
                  patch.object(p10_guard, "sources", return_value=(original, current)),
                  redirect_stdout(StringIO()) as output):
                self.assertEqual(p10_guard.main(), code)
            report = json.loads(output.getvalue())
            self.assertEqual(report["delta"]["branches"], code)
            self.assertEqual(report["delta"]["excess_branches"], code)
            self.assertEqual(report["before"]["duplicate_rate"], 0)
            self.assertEqual(report["after"]["max_branches"], 19 + code)
            self.assertEqual(len(report["violations"]), code)

    def test_layout(self):
        check_layout(100, 60, [[0, 0, 100, 60]])
        for rect in ([-1, 0, 50, 40], [20, 15, 101, 30], [0, 20, 40, 61], [0, 0, 0, 10]):
            with self.assertRaises(ValueError):
                check_layout(100, 60, [rect])

    def test_execution_receipts(self):
        output = "\n".join(f"test {name} ... ok" for name in REQUIRED)
        self.assertFalse(missing_tests(output))
        for name in REQUIRED:
            for fake in ("ignored", "FAILED", "ok extra"):
                self.assertIn(
                    name, missing_tests(output.replace(name + " ... ok", name + " ... " + fake))
                )


if __name__ == "__main__":
    unittest.main()
