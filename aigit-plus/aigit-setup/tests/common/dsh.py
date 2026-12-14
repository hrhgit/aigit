#!/usr/bin/env python3
"""Emulate dsh profile add/remove while preserving unrelated profile data."""

import json
import os
from pathlib import Path
import sys


home = Path(os.environ["DSH_HOME"])
root = home.parent
args = sys.argv[1:]
with (root / "dsh.log").open("a", encoding="utf-8") as log:
    print(json.dumps(args), file=log)

if len(args) != 5 or args[:2] != ["plugin", "--profile"]:
    raise SystemExit(f"unexpected dsh command: {args}")

profile, action, package = args[2], args[3], args[4]
failure = root / "dsh-fail.json"
if failure.exists() and json.loads(failure.read_text(encoding="utf-8")) == {
    "profile": profile,
    "action": action,
}:
    print(f"simulated dsh failure for {profile} {action}", file=sys.stderr)
    raise SystemExit(17)

manifest = home / "profiles" / profile / "package.json"
manifest.parent.mkdir(parents=True, exist_ok=True)
data = json.loads(manifest.read_text(encoding="utf-8")) if manifest.exists() else {}
bundles = data.setdefault("dsh", {}).setdefault("profile", {}).setdefault("bundles", [])
dependencies = data.setdefault("dependencies", {})
module = manifest.parent / "node_modules" / "aigit-agent"

if action == "add":
    package_dir = Path(package)
    if not package_dir.is_absolute() or not (package_dir / "cordis.patch.yml").is_file():
        raise SystemExit(f"invalid aigit-agent package directory: {package}")
    if json.loads((package_dir / "package.json").read_text(encoding="utf-8"))["name"] != "aigit-agent":
        raise SystemExit(f"unexpected dsh package: {package}")
    module.parent.mkdir(exist_ok=True)
    if module.is_symlink():
        module.unlink()
    module.symlink_to(package_dir, target_is_directory=True)
    # DSH activates only new direct dependencies.
    if "aigit-agent" not in dependencies and "aigit-agent" not in bundles:
        bundles.append("aigit-agent")
    dependencies["aigit-agent"] = f"link:{package_dir}"
elif action == "remove" and package == "aigit-agent":
    module.unlink(missing_ok=True)
    data["dsh"]["profile"]["bundles"] = [name for name in bundles if name != package]
    del dependencies[package]
    if not dependencies:
        del data["dependencies"]
else:
    raise SystemExit(f"unexpected dsh action: {args}")

manifest.write_text(json.dumps(data, ensure_ascii=False) + "\n", encoding="utf-8")
