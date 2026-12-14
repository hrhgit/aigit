#!/usr/bin/env python3
"""Emulate the Codex plugin CLI for a private CODEX_HOME."""

import json
import os
from pathlib import Path
import shutil
import sys

root = Path(__file__).resolve().parent.parent
args = sys.argv[1:]
with (root / "codex.log").open("a", encoding="utf-8") as log:
    print(*args, file=log)

home = Path(os.environ["CODEX_HOME"])
if home != root / ".codex":
    sys.exit("unexpected CODEX_HOME")
source = home / "aigit-marketplace"
cache = home / "plugins/cache/aigit/aigit-agent"
config = home / "config.toml"
text = config.read_text(encoding="utf-8") if config.exists() else ""
market = f'[marketplaces.aigit]\nsource_type = "local"\nsource = {json.dumps(str(source), ensure_ascii=False)}\n'
plugin = '[plugins."aigit-agent@aigit"]\nenabled = true\n'

if args == ["plugin", "marketplace", "add", str(source)]:
    text += market
elif args == ["plugin", "add", "aigit-agent@aigit", "--json"]:
    manifest = json.loads((source / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))
    shutil.copytree(source, cache / manifest["version"])
    text += plugin
elif args == ["plugin", "remove", "aigit-agent@aigit", "--json"]:
    text = text.replace(plugin, "")
    shutil.rmtree(cache)
elif args == ["plugin", "marketplace", "remove", "aigit"]:
    text = text.replace(market, "")
else:
    sys.exit(f"unexpected codex command: {args}")

config.write_text(text, encoding="utf-8")
if args[-1] == "--json":
    print(json.dumps({"pluginId": "aigit-agent@aigit"}))
