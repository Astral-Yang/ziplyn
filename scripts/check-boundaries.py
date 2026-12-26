"""Check the resolved Cargo graph, including target-specific dependencies."""

import json
from pathlib import Path
import re
import subprocess


def check(graph):
    packages = {p["id"]: p for p in graph["packages"]}
    names = {p["name"] for p in packages.values()}
    deps = {n["id"]: n["dependencies"] for n in graph["resolve"]["nodes"]}
    pending = [i for i in graph["workspace_members"] if packages[i]["name"] == "ziplark-core"]
    if len(pending) != 1:
        raise SystemExit("Expected one ziplark-core workspace member")
    seen = set()
    while pending:
        node = pending.pop()
        if node not in seen:
            seen.add(node)
            pending.extend(deps[node])

    errors = []
    for node in seen:
        name = packages[node]["name"]
        if name.split("-")[0] in {"cpui", "winit", "egui", "eframe", "iced", "gtk", "gtk4", "slint"}:
            errors.append(f"GUI dependency in ziplark-core: {name}")
    for name in names:
        if name.split("-")[0] in {"tauri", "wry", "webkit2gtk", "webkit6", "webview2", "webview", "deno_core", "v8"}:
            errors.append(f"WebView or JS runtime in workspace: {name}")

    notices = Path("THIRD_PARTY_LICENSES.md").read_text(encoding="utf-8")
    listed = {}
    section = notices.partition("## Bundled & Resolved Rust Crates")[2].partition("## Notes")[0]
    for license_id, entries in re.findall(r"^\*\*(.+?)\*\*\n(.+)$", section, re.MULTILINE):
        for item in re.findall(r"`([\w-]+ [0-9][^\s`]*)`", entries):
            if item in listed:
                errors.append(f"Duplicate third-party notice: {item}")
            listed[item] = license_id
    resolved = {
        f"{p['name']} {p['version']}": p["license"] for p in packages.values() if p["source"]
    }
    for item in sorted(resolved.keys() - listed.keys()):
        errors.append(f"Missing third-party notice: {item}")
    for item in sorted(listed.keys() - resolved.keys()):
        errors.append(f"Stale third-party notice: {item}")
    for item in sorted(listed.keys() & resolved.keys()):
        if listed[item] != resolved[item]:
            errors.append(f"License mismatch for {item}: {listed[item]} vs Cargo {resolved[item]}")
    for file, markers in {
        "LICENSE": ["Copyright (c) 2026 doaipm"],
        "NOTICE": ["CPUI", "Apache License, Version 2.0"],
        "THIRD_PARTY_LICENSES.md": ["The UnRAR sources may be used", "Alexander Roshal"],
    }.items():
        contents = Path(file).read_text(encoding="utf-8")
        for marker in markers:
            if marker not in contents:
                errors.append(f"{file} missing {marker!r}")
    if errors:
        raise SystemExit("\n".join(errors))
    print(f"Checked {len(seen)} core graph nodes and {len(resolved)} third-party packages")


if __name__ == "__main__":
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--all-features", "--format-version", "1"]
    )
    check(json.loads(metadata))
