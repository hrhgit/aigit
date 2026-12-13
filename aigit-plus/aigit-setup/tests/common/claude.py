#!/usr/bin/env python3
"""Simulate the Claude plugin CLI in an isolated installation."""

import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
if len(args) < 2 or args[0] != "plugin":
    sys.exit(1)
op = args[1]
plugin = "aigit-agent@aigit"
project = Path(".claude/settings.json")
user = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude") / "settings.json"


def load(path):
    if not path.is_file():
        return {}
    data = json.loads(path.read_text(encoding="utf-8"))
    return data if isinstance(data, dict) else {}


if op == "list":
    result = []
    if load(project).get("enabledPlugins", {}).get(plugin) is True:
        result.append(dict(id=plugin, scope="project", enabled=True, projectPath=os.getcwd()))
    if load(user).get("enabledPlugins", {}).get(plugin) is True:
        result.append(dict(id=plugin, scope="user", enabled=True))
    print(json.dumps(result))
    sys.exit(0)

if op not in ("install", "uninstall"):
    sys.exit(1)
log = Path(__file__).with_suffix(".log")
with log.open("a", encoding="utf-8") as out:
    print(json.dumps(args), file=out)
fail = log.with_suffix(".fail")
failure = fail.read_text() if fail.exists() else ""
if failure == op:
    sys.exit(f"simulated claude {op} failure")

scope = args[args.index("--scope") + 1] if "--scope" in args else "user"
path = project if scope == "project" else user
if op == "install" or path.is_file():
    data = load(path)
    enabled = data.setdefault("enabledPlugins", {})
    if op == "install":
        path.parent.mkdir(parents=True, exist_ok=True)
        enabled[plugin] = True
    else:
        enabled.pop(plugin, None)
    path.write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
    if failure == f"after-{op}":
        sys.exit(f"simulated claude failure after {op}")
print('{"outcome":"ok"}')
