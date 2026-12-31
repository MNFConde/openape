"""Standard-library tests for check-ui-boundary.py."""

import importlib.util
import io
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "check_ui_boundary", Path(__file__).with_name("check-ui-boundary.py")
)
checker = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = checker
SPEC.loader.exec_module(checker)


def package(name, *dependencies):
    return {
        "name": name,
        "dependencies": [{"name": dependency} for dependency in dependencies],
    }


def metadata(*packages):
    return {"packages": list(packages)}


class UiBoundaryRules(unittest.TestCase):
    def test_core_cannot_reach_daemon_via_helper(self):
        graph = metadata(package("openape-session", "helper"), package("helper", "openape-daemon"))
        self.assertTrue(any("openape-session -> helper -> openape-daemon" in v for v in checker.check(graph)))

    def test_application_clients_only_use_daemon_as_test_fixture(self):
        for client in ("openape-cli","openape-desktop-source"):
            fixture = package(client,"openape-daemon")
            fixture["dependencies"][0]["kind"] = "dev"
            self.assertFalse(checker.check(metadata(fixture)))
            fixture["dependencies"][0]["kind"] = None
            self.assertTrue(checker.check(metadata(fixture)))
        self.assertTrue(checker.check(metadata(package("openape-ui-gpui","openape-cli"))))

    def test_current_desktop_layers_pass(self):
        data = metadata(
            package("openape-ui-gpui", "gpui-kit", "openape-desktop-source", "openape-workbench"),
            package("openape-ui-tauri", "tauri"),
            package("openape-desktop-source", "openape-workbench", "openape-proto", "tonic", "tokio"),
            package("openape-workbench"),
            package("openape-proto", "tonic"),
            package("openape-daemon", "openape-proto"),
        )
        self.assertEqual(checker.check(data), [])

    def test_core_cannot_reach_ui_packages_transitively(self):
        data = metadata(
            package("openape-daemon", "openape-assembly"),
            package("openape-assembly", "openape-ui-gpui"),
            package("openape-ui-gpui", "gpui-kit"),
            package("openape-cli", "openape-client-state"),
            package("openape-client-state", "openape-workbench"),
            package("openape-workbench"),
        )
        issues = checker.check(data)
        self.assertIn("VIOLATION openape-daemon -> openape-assembly -> openape-ui-gpui: UI crate dependency", issues)
        self.assertIn("VIOLATION openape-cli -> openape-client-state -> openape-workbench: openape-workbench dependency", issues)

    def test_desktop_source_may_use_workbench_and_proto_but_not_framework(self):
        allowed = metadata(
            package("openape-desktop-source", "openape-workbench", "openape-proto"),
            package("openape-workbench"),
            package("openape-proto"),
        )
        self.assertEqual(checker.check(allowed), [])

        rejected = metadata(
            package("openape-desktop-source", "openape-workbench", "gpui-kit"),
            package("openape-workbench"),
        )
        self.assertEqual(
            checker.check(rejected),
            ["VIOLATION openape-desktop-source -> gpui-kit: UI framework dependency"],
        )

    def test_shell_is_std_only_and_confined_to_desktop(self):
        issues = checker.check(metadata(
            package("openape-daemon", "openape-desktop-shell"),
            package("openape-desktop-shell", "tokio"),
        ))
        self.assertEqual(issues, [
            "VIOLATION openape-daemon -> openape-desktop-shell: desktop UI crate dependency",
            "VIOLATION openape-desktop-shell -> tokio: openape-desktop-shell must depend only on std",
        ])

    def test_workbench_must_only_use_std(self):
        data = metadata(
            package("openape-workbench", "openape-proto"),
            package("openape-proto"),
        )
        self.assertEqual(
            checker.check(data),
            ["VIOLATION openape-workbench -> openape-proto: openape-workbench must depend only on std"],
        )

    def test_main_uses_locked_no_deps_metadata(self):
        calls = []

        def fake_check_output(command, **kwargs):
            calls.append((command, kwargs))
            return '{"packages": []}'

        with patch.object(checker.subprocess, "check_output", side_effect=fake_check_output), redirect_stdout(io.StringIO()):
            result = checker.main()

        self.assertEqual(result, 0)
        self.assertEqual(calls[0][0], ("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))


if __name__ == "__main__":
    unittest.main()
