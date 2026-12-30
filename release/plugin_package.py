"""Build the single-plugin packaging plan from a release manifest and cargo metadata."""

import json
import re
import sys
from pathlib import Path, PurePosixPath


ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


def validate_requires(raw):
    if raw is None:
        return {}
    if not isinstance(raw, dict):
        raise ValueError("requires 须为对象映射：{插件名: 版本范围}")
    out = {}
    for dep, req in raw.items():
        if not isinstance(dep, str) or not ID_RE.fullmatch(dep):
            raise ValueError(f"requires 中的依赖名不合法：{dep!r}")
        if not isinstance(req, str) or not req.strip():
            raise ValueError(f"requires.{dep} 须指定非空版本范围")
        out[dep] = req.strip()
    return out


def workspace_version(metadata):
    """Go programs carry the version of the whole repository, that of aigit itself."""
    workspace = set(metadata["workspace_members"])
    members = [p for p in metadata["packages"] if p["id"] in workspace]
    return next((p for p in members if p["name"] == "aigit"), members[0])["version"]


def go_programs(manifest, root):
    """Entrypoints written in Go, mapped to their package directory in the repository."""
    programs = manifest.get("go", {})
    if not isinstance(programs, dict):
        raise ValueError("go 须把入口名映射到仓库内的 Go 包目录")
    for name, source in programs.items():
        if name not in manifest["entrypoints"]:
            raise ValueError(f"go 里的 {name} 不在 entrypoints 里")
        if (
            not isinstance(source, str)
            or not re.fullmatch(r"[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*", source)
            or not any((root / source).glob("*.go"))
        ):
            raise ValueError(f"入口 {name} 的 Go 包目录无效：{source!r}")
    return programs


def ts_programs(manifest, root):
    """Entrypoints written in TypeScript (Deno), mapped to their package directory in the repository."""
    programs = manifest.get("ts", {})
    if not isinstance(programs, dict):
        raise ValueError("ts 须把入口名映射到仓库内的 TypeScript 目录")
    for name, source in programs.items():
        if name not in manifest["entrypoints"]:
            raise ValueError(f"ts 里的 {name} 不在 entrypoints 里")
        if (
            not isinstance(source, str)
            or not re.fullmatch(r"[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*", source)
            or not (root / source / "src" / "main.ts").is_file()
        ):
            raise ValueError(f"入口 {name} 的 TypeScript 目录无效：{source!r}")
    return programs


def plan(
    manifest_path,
    target,
    platform,
    suffix,
    requested_version,
    commit,
    dirty,
    allow_dev="0",
):
    with manifest_path.open(encoding="utf-8") as source:
        manifest = json.load(source)
    plugin = manifest_path.stem
    if not isinstance(manifest, dict) or manifest.get("schema") not in (1, 2) or manifest.get("id") != plugin:
        raise ValueError("插件清单须使用 schema 1 或 2，id 须与文件名一致")
    platforms = manifest.get("platforms", ["linux", "windows", "macos"])
    if not isinstance(platforms, list) or not all(
        item in ("linux", "windows", "macos") for item in platforms
    ):
        raise ValueError("platforms 须列出支持的系统（linux、windows、macos）")
    if platform not in platforms:
        raise ValueError(f"插件 {plugin} 不支持目标 {target}，支持的系统：{', '.join(platforms)}")

    requires = validate_requires(manifest.get("requires"))
    if plugin in requires:
        raise ValueError(f"插件 {plugin} 不能依赖自身")
    daemon = manifest.get("daemon", False)
    if not isinstance(daemon, bool):
        raise ValueError("daemon 须为布尔值")

    metadata = json.load(sys.stdin)
    workspace_root = Path(metadata["workspace_root"])
    workspace = set(metadata["workspace_members"])
    binaries = {}
    for package in metadata["packages"]:
        if package["id"] in workspace:
            for binary in package["targets"]:
                if "bin" in binary["kind"]:
                    binaries.setdefault(binary["name"], []).append(package)

    entrypoints = manifest["entrypoints"]
    if not isinstance(entrypoints, list) or not all(isinstance(name, str) for name in entrypoints):
        raise ValueError("entrypoints 须列出程序名")
    if not entrypoints or len(set(entrypoints)) != len(entrypoints):
        raise ValueError("entrypoints 须至少声明一个入口，且不能重复")

    go = go_programs(manifest, workspace_root)
    ts = ts_programs(manifest, workspace_root)
    overlap = set(go) & set(ts)
    if overlap:
        raise ValueError(f"入口不能同时声明为 go 和 ts：{', '.join(sorted(overlap))}")
    manifest.pop("go", None)
    manifest.pop("ts", None)
    manifest.pop("frozen", None)
    rows = []
    versions = set()
    for name in entrypoints:
        if name in go:
            rows.append(("go", go[name], name))
            versions.add(workspace_version(metadata))
            continue
        if name in ts:
            rows.append(("ts", ts[name], name))
            versions.add(workspace_version(metadata))
            continue
        owners = binaries.get(name, [])
        if len(owners) != 1:
            raise ValueError(f"入口 {name} 须对应唯一的 workspace bin 目标")
        package = owners[0]
        rows.append(("bin", package["name"], name))
        versions.add(package["version"])
    if len(versions) != 1:
        raise ValueError(f"同一插件包的入口须使用相同的 Cargo 版本：{', '.join(sorted(versions))}")
    (cargo_version,) = versions
    if requested_version:
        if allow_dev == "1":
            version = requested_version
        elif requested_version != cargo_version:
            raise ValueError(f"指定版本 {requested_version} 与插件的 Cargo 版本 {cargo_version} 不一致")
        else:
            version = cargo_version
    else:
        version = cargo_version

    assets = manifest.get("assets", {})
    if not isinstance(assets, dict):
        raise ValueError("assets 须把包内目录名映射到仓库内源目录")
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

    manifest["schema"] = 2
    manifest["version"] = version
    manifest["entrypoints"] = [{"name": name, "path": f"bin/{name}{suffix}"} for name in entrypoints]
    manifest["requires"] = requires
    manifest["daemon"] = daemon
    manifest["assets"] = list(assets)
    manifest["build"] = {"target": target, "cargo_version": cargo_version, "commit": commit, "dirty": dirty == "1"}
    return [("version", version), *rows, ("manifest", json.dumps(manifest))]


if __name__ == "__main__":
    manifest_path = Path(sys.argv[1])
    try:
        for row in plan(manifest_path, *sys.argv[2:]):
            print(*row, sep="\t")
    except (KeyError, OSError, ValueError) as error:
        sys.exit(f"{manifest_path}: {error}")
