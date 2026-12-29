"""Assemble unified core/ + plugins/<id>/ layout and release.json inside a bundle directory."""

import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

from plugin_package import validate_requires

DEFAULT_SET = [
    "agent",
    "bigfile",
    "card",
    "crosscheck",
    "daemon",
    "disk",
    "dispatch",
    "files",
    "graph",
    "issue",
    "line",
    "mergedriver",
    "parallel",
    "park",
    "platform",
    "review",
    "setup",
    "test",
    "web",
]
MULTI_SET = ["board", "github", "message", "multi", "server", "site", "versions"]


def link_or_copy(src: Path, dst: Path):
    dst.parent.mkdir(parents=True, exist_ok=True)
    if dst.exists() or dst.is_symlink():
        dst.unlink()
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def tree_sha256(root: Path) -> str:
    h = hashlib.sha256()
    files = sorted(
        p.relative_to(root).as_posix()
        for p in root.rglob("*")
        if p.is_file() and not p.is_symlink()
    )
    for rel in files:
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update((root / rel).read_bytes())
        h.update(b"\0")
    return h.hexdigest()


def build_bundle(
    repo_root: Path,
    raw_bin_dir: Path,
    pkg_dir: Path,
    version: str,
    target: str,
    platform: str,
    suffix: str,
    commit: str,
    dirty: str,
    cargo_version: str,
):
    core_dir = pkg_dir / "core"
    core_bin = core_dir / "bin" / f"aigit{suffix}"
    aigit_src = raw_bin_dir / f"aigit{suffix}"
    if not aigit_src.is_file():
        raise ValueError(f"缺少核心程序：{aigit_src}")
    link_or_copy(aigit_src, core_bin)

    core_assets = []
    skills_src = repo_root / "skills"
    if skills_src.is_dir():
        for skill_dir in sorted(skills_src.iterdir()):
            if skill_dir.is_dir() and (skill_dir / "SKILL.md").is_file():
                shutil.copytree(
                    skill_dir, core_dir / "skills" / skill_dir.name, dirs_exist_ok=True
                )
        if (core_dir / "skills").is_dir():
            core_assets.append("skills")

    core_manifest = {
        "schema": 2,
        "id": "core",
        "version": version,
        "entrypoints": [{"name": "aigit", "path": f"bin/aigit{suffix}"}],
        "requires": {},
        "daemon": False,
        "interfaces": {"kernel_request": 2},
        "capabilities": {"commands": ["aigit"], "points": []},
        "assets": core_assets,
        "build": {"target": target, "cargo_version": cargo_version, "commit": commit, "dirty": dirty == "1"},
    }
    (core_dir / "plugin.json").write_text(
        json.dumps(core_manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    plugins_out = {}
    manifests_dir = repo_root / "release" / "plugins"
    for manifest_path in sorted(manifests_dir.glob("*.json")):
        raw = json.loads(manifest_path.read_text(encoding="utf-8"))
        pid = raw["id"]
        platforms = raw.get("platforms", ["linux", "windows", "macos"])
        if platform not in platforms:
            continue
        entrypoints = raw["entrypoints"]
        if not all((raw_bin_dir / f"{name}{suffix}").is_file() for name in entrypoints):
            continue
        requires = validate_requires(raw.get("requires"))
        daemon = bool(raw.get("daemon", False))
        pdir = pkg_dir / "plugins" / pid
        for name in entrypoints:
            link_or_copy(raw_bin_dir / f"{name}{suffix}", pdir / "bin" / f"{name}{suffix}")

        assets_map = raw.get("assets", {})
        asset_names = []
        for asset_name, rel_src in assets_map.items():
            src_dir = repo_root / rel_src
            shutil.copytree(src_dir, pdir / asset_name, dirs_exist_ok=True)
            asset_names.append(asset_name)

        p_manifest = {
            "schema": 2,
            "id": pid,
            "version": version,
            "entrypoints": [
                {"name": name, "path": f"bin/{name}{suffix}"} for name in entrypoints
            ],
            "requires": requires,
            "daemon": daemon,
            "interfaces": raw.get("interfaces", {}),
            "capabilities": raw.get("capabilities", {}),
            "assets": asset_names,
            "build": {"target": target, "cargo_version": cargo_version, "commit": commit, "dirty": dirty == "1"},
        }
        (pdir / "plugin.json").write_text(
            json.dumps(p_manifest, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        plugins_out[pid] = {
            "version": version,
            "requires": requires,
            "daemon": daemon,
            "path": f"plugins/{pid}/",
            "sha256": tree_sha256(pdir),
        }

    sets = {
        "default": [pid for pid in DEFAULT_SET if pid in plugins_out],
    }
    multi_present = [pid for pid in MULTI_SET if pid in plugins_out]
    if multi_present:
        sets["multi"] = multi_present
    sets["all"] = sorted(plugins_out)

    release_manifest = {
        "schema": 1,
        "version": version,
        "target": target,
        "commit": commit,
        "dirty": dirty == "1",
        "core": {
            "version": version,
            "path": "core/",
            "sha256": tree_sha256(core_dir),
        },
        "plugins": plugins_out,
        "sets": sets,
    }
    (pkg_dir / "release.json").write_text(
        json.dumps(release_manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    build_bundle(
        Path(sys.argv[1]),
        Path(sys.argv[2]),
        Path(sys.argv[3]),
        sys.argv[4],
        sys.argv[5],
        sys.argv[6],
        sys.argv[7],
        sys.argv[8],
        sys.argv[9],
        sys.argv[10],
    )
