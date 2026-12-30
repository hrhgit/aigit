#!/usr/bin/env python3
"""按 f1b60384 固定的主干历史复算共用库引起的正式包重编范围。"""
from collections import Counter
from io import BytesIO
import json
from pathlib import Path
import subprocess
import tarfile
import tomllib


REVISION = "cd46dcf8615a3439b64287e90d9eddd227e56d7f"
LANDINGS = 400
KIT = "aigit-plugin-kit"
KIT_DIR = f"aigit-plus/{KIT}/"
TEST_KIT = "aigit-test-kit"
DIAGNOSTICS = "aigit-diagnostics-kit"
# 这次只碰了原 testing/mod.rs，实际改的是共享的生产环境清理函数。
ENV_ONLY = "2f92754a"
# 历史含多个使用不同包边界的提交，统一用拆分前的清单计算。
def git(*args):
    return subprocess.check_output(["git", *args])


def before_graph():
    files = git("ls-tree", "-r", "--name-only", REVISION).decode().splitlines()
    manifests = [name for name in files if Path(name).name == "Cargo.toml"]
    archive = git("archive", REVISION, "--", *manifests)
    with tarfile.open(fileobj=BytesIO(archive)) as contents:
        workspace = tomllib.load(contents.extractfile("Cargo.toml"))
        packages = [
            tomllib.load(contents.extractfile(f"{member}/Cargo.toml"))
            for member in workspace["workspace"]["members"]
        ]
    graph = {}
    for pkg in packages:
        sections = [pkg, *pkg.get("target", {}).values()]
        graph[pkg["package"]["name"]] = {
            options.get("package", name) if isinstance(options, dict) else name
            for section in sections
            for kind in ("dependencies", "build-dependencies")
            for name, options in section.get(kind, {}).items()
        }
    return graph


def after_graph():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--locked", "--offline", "--format-version", "1"]
    ))
    return {
        pkg["name"]: {dep["name"] for dep in pkg["dependencies"] if dep["kind"] != "dev"}
        for pkg in metadata["packages"]
    }


def landings():
    output = git("log", "--first-parent", f"-{LANDINGS}", "--diff-merges=first-parent",
                 "--format=@%H", "--name-only", "--no-renames", REVISION)
    rows = {}
    for line in output.decode().splitlines():
        if line.startswith("@"):
            commit = line[1:]
            rows[commit] = []
        elif line.startswith(KIT_DIR):
            rows[commit].append(line.removeprefix(KIT_DIR))
    assert len(rows) == LANDINGS
    return rows


def package_for(path, commit, split_test, split_diagnostics):
    test_files = {"src/log_tests.rs", "src/platform/procs_macos_tests.rs"}
    if path.startswith("tests/") or path in test_files or path.endswith("/tests.rs"):
        return None
    if split_test and path.startswith("src/testing/") and not commit.startswith(ENV_ONLY):
        return None
    if split_diagnostics and (path == "src/diagnostics.rs" or path.startswith("src/diagnostics/")):
        return DIAGNOSTICS
    return KIT


def dependents(changed, graph):
    dirty = set(changed)
    while extra := {pkg for pkg, deps in graph.items() if deps & dirty} - dirty:
        dirty.update(extra)
    return dirty


def report(label, graph, rows, split_test=False, split_diagnostics=False):
    counts = Counter()
    for commit, paths in rows.items():
        if not paths:
            continue
        changed = {
            package_for(path, commit, split_test, split_diagnostics)
            for path in paths
        } - {None}
        counts[len(dependents(changed, graph) - {TEST_KIT})] += 1
    total = sum(number * count for number, count in counts.items())
    print(f"{label}: {total}/{counts.total()} = {total / counts.total():.2f}, "
          f"/{LANDINGS} = {total / LANDINGS:.2f}; {dict(sorted(counts.items()))}")


def main():
    before = before_graph()
    after = after_graph()
    assert TEST_KIT in after and DIAGNOSTICS in after
    stage1 = {pkg: deps - {DIAGNOSTICS} for pkg, deps in after.items() if pkg != DIAGNOSTICS}
    rows = landings()
    print(f"{tuple(rows)[-1][:12]}..{REVISION[:12]} (含两端)，{len(rows)} 次")
    report("拆前", before, rows)
    report("拆测试工具", stage1, rows, split_test=True)
    report("再拆编译诊断", after, rows, split_test=True, split_diagnostics=True)
    print("单改编译诊断牵动", len(dependents({DIAGNOSTICS}, after)), "个正式包")
    print("单改测试工具牵动", len(dependents({TEST_KIT}, after) - {TEST_KIT}), "个正式包")


if __name__ == "__main__":
    main()
