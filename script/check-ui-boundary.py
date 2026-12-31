#!/usr/bin/env python3
"""Reject UI dependencies in core, daemon, CLI, and workbench code."""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMMAND = ("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1")
UI_FRAMEWORK_ALLOWLIST = frozenset({"openape-ui-gpui", "openape-ui-tauri"})
WORKBENCH = "openape-workbench"
DESKTOP_SOURCE = "openape-desktop-source"
DESKTOP_SHELL = "openape-desktop-shell"
FRAMEWORK_FAMILIES = (
    "cpui", "crossterm", "dioxus", "eframe", "egui", "fltk", "gpui",
    "gtk", "iced", "leptos", "nsh", "qt", "ratatui", "slint", "tauri",
    "tui", "webview2", "winit", "wry", "yew",
)

def _normalized(name: str) -> str:
    return name.lower().replace("-", "_")

def _is_framework(name: str) -> bool:
    normalized = _normalized(name)
    return any(normalized == f or normalized.startswith(f"{f}_") for f in FRAMEWORK_FAMILIES)

def _is_ui_crate(name: str) -> bool:
    return name in UI_FRAMEWORK_ALLOWLIST or name.startswith("openape-ui-")

def _dependency_graph(metadata: dict) -> dict[str, tuple[str, ...]]:
    packages = metadata.get("packages")
    if not isinstance(packages, list):
        raise ValueError("cargo metadata 缺少 packages")
    return {
        package["name"]: tuple(sorted({
            dependency["name"]
            for dependency in package.get("dependencies", [])
            if isinstance(dependency, dict) and isinstance(dependency.get("name"), str)
        }))
        for package in packages
        if isinstance(package, dict) and isinstance(package.get("name"), str)
    }

def check(metadata: dict) -> list[str]:
    graph = _dependency_graph(metadata)
    violations: set[str] = set()

    def fail(chain: tuple[str, ...], reason: str) -> None:
        violations.add(f"VIOLATION {' -> '.join(chain)}: {reason}")
    # 客户端可在集成测试中启动真实 daemon，生产代码只能走协议。
    for package in metadata["packages"]:
        if not isinstance(package, dict) or not isinstance(package.get("name"), str):
            continue
        client = package["name"]
        for edge in package.get("dependencies", []):
            if not isinstance(edge, dict):
                continue
            target = edge.get("name")
            if target not in ("openape-cli", "openape-daemon"):
                continue
            if (target == "openape-daemon" and edge.get("kind") == "dev"
                    and client in ("openape-cli", DESKTOP_SOURCE)):
                continue
            fail((client, target), "application dependency")
    for model in (WORKBENCH, DESKTOP_SHELL):
        for dependency in graph.get(model, ()):
            fail((model, dependency), f"{model} must depend only on std")
    for root in sorted(graph):
        if root in (WORKBENCH, DESKTOP_SHELL) or root in UI_FRAMEWORK_ALLOWLIST:
            continue
        def visit(package: str, chain: tuple[str, ...], active: set[str]) -> None:
            for dependency in graph.get(package, ()):
                if len(chain) > 1 and dependency in ("openape-cli", "openape-daemon"):
                    fail(chain + (dependency,), "application dependency")
                if _is_framework(dependency):
                    fail(chain + (dependency,), "UI framework dependency")
                elif _is_ui_crate(dependency):
                    fail(chain + (dependency,), "UI crate dependency")
                elif dependency in (DESKTOP_SOURCE, DESKTOP_SHELL):
                    fail(chain + (dependency,), "desktop UI crate dependency")
                elif dependency == WORKBENCH:
                    if root != DESKTOP_SOURCE:
                        fail(chain + (dependency,), "openape-workbench dependency")
                elif dependency in graph and dependency not in active:
                    visit(dependency, chain + (dependency,), active | {dependency})

        visit(root, (root,), {root})
    return sorted(violations)

def main() -> int:
    try:
        payload = subprocess.check_output(
            COMMAND,
            cwd=ROOT,
            text=True,
        )
        violations = check(json.loads(payload))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    for violation in violations:
        print(violation)
    if violations:
        print(f"FAIL: {len(violations)} UI boundary violation(s)")
        return 1
    print("OK: UI boundary intact")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
