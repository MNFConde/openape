import unittest
from p10_guard import violations, check_layout, missing_tests, REQUIRED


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
