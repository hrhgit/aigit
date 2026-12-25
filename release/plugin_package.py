"""Build the single-plugin packaging plan from a release manifest and cargo metadata."""

import json
import re
import sys
from pathlib import Path, PurePosixPath


def plan(manifest_path, target, platform, suffix, requested_version, commit, dirty):
    with manifest_path.open(encoding="utf-8") as source:
        manifest = json.load(source)
    plugin = manifest_path.stem
    if not isinstance(manifest, dict) or manifest.get("schema") != 1 or manifest.get("id") != plugin:
        raise ValueError("插件清单须使用 schema 1，id 须与文件名一致")
    platforms = manifest.get("platforms", ["linux", "windows", "macos"])
    if not isinstance(platforms, list) or not all(
        item in ("linux", "windows", "macos") for item in platforms
    ):
        raise ValueError("platforms 须列出支持的系统（linux、windows、macos）")
    if platform not in platforms:
        raise ValueError(f"插件 {plugin} 不支持目标 {target}，支持的系统：{', '.join(platforms)}")

    metadata = json.load(sys.stdin)
    workspace = set(metadata["workspace_members"])
    binaries = {}
    for package in metadata["packages"]:
        if package["id"] in workspace:
            for binary in package["targets"]:
                if "bin" in binary["kind"]:
                    binaries.setdefault(binary["name"], []).append(package)

    entrypoints = manifest["entrypoints"]
    if not isinstance(entrypoints, list) or not all(isinstance(name, str) for name in entrypoints):
        raise ValueError("entrypoints 须列出 Cargo bin 目标名")
    if not entrypoints or len(set(entrypoints)) != len(entrypoints):
        raise ValueError("entrypoints 须至少声明一个入口，且不能重复")

    rows = []
    versions = set()
    for name in entrypoints:
        owners = binaries.get(name, [])
        if len(owners) != 1:
            raise ValueError(f"入口 {name} 须对应唯一的 workspace bin 目标")
        package = owners[0]
        rows.append(("bin", package["name"], name))
        versions.add(package["version"])
    if len(versions) != 1:
        raise ValueError(f"同一插件包的入口须使用相同的 Cargo 版本：{', '.join(sorted(versions))}")
    version, = versions
    if requested_version and requested_version != version:
        raise ValueError(f"指定版本 {requested_version} 与插件的 Cargo 版本 {version} 不一致")

    assets = manifest.get("assets", {})
    if not isinstance(assets, dict):
        raise ValueError("assets 须把包内目录名映射到仓库内源目录")
    workspace_root = Path(metadata["workspace_root"])
    for name, source in assets.items():
        if name == "bin" or not re.fullmatch(r"[a-z][a-z0-9_-]*", name):
            raise ValueError(f"资源目录名不合法：{name}")
        if not isinstance(source, str) or any(char in source for char in "\\\t\r\n"):
            raise ValueError(f"资源 {name} 须使用仓库相对目录")
        relative = PurePosixPath(source)
        if not relative.parts or relative.is_absolute() or ".." in relative.parts:
            raise ValueError(f"资源 {name} 须使用仓库相对目录")
        if not (workspace_root / relative).is_dir():
            raise ValueError(f"资源源目录不存在：{source}")
        rows.append(("asset", name, relative.as_posix()))

    manifest["version"] = version
    manifest["entrypoints"] = [{"name": name, "path": f"bin/{name}{suffix}"} for name in entrypoints]
    manifest["assets"] = list(assets)
    manifest["build"] = {"target": target, "commit": commit, "dirty": dirty == "1"}
    return [("version", version), *rows, ("manifest", json.dumps(manifest))]


if __name__ == "__main__":
    manifest_path = Path(sys.argv[1])
    try:
        for row in plan(manifest_path, *sys.argv[2:]):
            print(*row, sep="\t")
    except (KeyError, OSError, ValueError) as error:
        sys.exit(f"{manifest_path}: {error}")
