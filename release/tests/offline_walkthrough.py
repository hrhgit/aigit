#!/usr/bin/env python3
"""Offline new-user release walkthrough for aigit (Linux / macOS POSIX).

Simulates local packaged archives from prebuilt binaries (e.g. offline debug builds)
and walks through install, two-workdir setup & collaboration, no-host agent skills
visibility, mounting standalone `demo`, hand-edited config preservation & `disk prune`,
idempotent/--force reinstall, and program rollback in a strictly isolated temp sandbox.
"""

import argparse
import hashlib
import json
import os
import platform
import shlex
import shutil
import signal
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
INSTALL_SH = REPO_ROOT / "release" / "install.sh"
HOSTS_SRC = REPO_ROOT / "aigit-plus" / "aigit-agent" / "hosts"
SKILLS_SRC = REPO_ROOT / "skills"
DEFAULT_ADAPTER = REPO_ROOT / "aigit-plus" / "aigit-agent" / "examples" / "demo-host" / "aigit-agent-demo"

sys.path.insert(0, str(REPO_ROOT / "release"))
from bundle_manifest import build_bundle, tree_sha256

OLD_VER = "0.4.0-dev.1+11111111"
CUR_VER = "0.4.0-dev.2+22222222"
BASE_BINS = (
    "aigit", "aigit-agent", "aigit-agent-hook", "aigit-agent-scripts",
    "aigit-autoland", "aigit-run", "aigit-notice", "aigit-delivery", "aigit-bigfile", "aigit-card",
    "aigit-issue", "aigit-sample", "aigit-dispatch", "aigit-fix", "aigit-line", "aigit-files",
    "aigit-keep", "aigit-daemon", "aigit-park", "aigit-crosscheck", "aigit-disk", "aigit-graph",
    "aigit-mergedriver", "aigit-parallel", "aigit-platform", "aigit-setup", "aigit-test",
    "aigit-who", "aigit-settings",
)
EXTRA_CUR_BINS = ("aigit-web", "aigit-review")
ALL_CUR_BINS = BASE_BINS + EXTRA_CUR_BINS

SYS_TOOLS = (
    "sh", "bash", "env", "git", "python3", "tar", "gzip", "sha256sum", "shasum",
    "awk", "sed", "grep", "cut", "tr", "basename", "dirname", "readlink", "mktemp", "find",
    "mkdir", "rm", "mv", "cp", "ln", "chmod", "tail", "uname", "cat", "sort",
    "head", "wc", "true", "false", "sleep", "cargo", "rustc",
)
FORBIDDEN_IN_SYSBIN = ("aigit", "claude", "codex", "agy", "dsh", "curl", "wget")
PROOF_BOUNDARIES = [
    "两个版本 使用同一批离线编译程序打包，验证升级时新增程序、退回清理与提示。",
    "本次程序退回严格证明：install.sh 的 SemVer 发现、SHA256 校验、版本目录隔离、稳定入口切换、tx.json 退回、换下程序移除及退回后对既有中心的操作。",
    "本次不证明：跨编译期旧版二进制行为差异、网络下载与跨平台打包（Windows install.ps1 / zigbuild glibc 约束）。",
]


class WalkthroughError(RuntimeError):
    pass


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise WalkthroughError(msg)


def detect_target() -> str:
    sys_name, machine = platform.system(), platform.machine()
    arch_map = {"x86_64": "x86_64", "amd64": "x86_64", "aarch64": "aarch64", "arm64": "aarch64"}
    arch = arch_map.get(machine)
    check(arch is not None, f"不支持的 CPU 架构：{machine}")
    if sys_name == "Linux":
        return f"{arch}-unknown-linux-gnu"
    if sys_name == "Darwin":
        return f"{arch}-apple-darwin"
    raise WalkthroughError(f"release/install.sh 仅用于 Linux/macOS，当前系统为 {sys_name}")


def run(args: list[str], cwd: Path, env: dict[str, str], inp: str | None = None, ok: bool = True) -> subprocess.CompletedProcess:
    res = subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=45,
    )
    if ok and res.returncode != 0:
        raise WalkthroughError(
            f"命令失败（exit={res.returncode}）：{' '.join(args)}\n"
            f"stdout: {res.stdout.strip()}\nstderr: {res.stderr.strip()}"
        )
    return res


def run_json(args: list[str], cwd: Path, env: dict[str, str], inp: str | None = None, ok: bool = True) -> tuple[int, dict]:
    res = run(args, cwd, env, inp=inp, ok=ok)
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError as err:
        raise WalkthroughError(
            f"输出不是合法 JSON（exit={res.returncode}，{' '.join(args)}）：{err}\n"
            f"stdout: {res.stdout.strip()}\nstderr: {res.stderr.strip()}"
        ) from err
    check(isinstance(data, dict), f"JSON 顶层不是对象（{' '.join(args)}）")
    return res.returncode, data


def build_sandbox(root: Path) -> tuple[Path, Path, Path, Path, dict[str, str]]:
    home, prefix, releases, sysbin = root / "home", root / "prefix", root / "releases", root / "sysbin"
    for d in (home, releases, sysbin):
        d.mkdir(parents=True)
    for name in SYS_TOOLS:
        target = sys.executable if name == "python3" else shutil.which(name)
        if target and not (sysbin / name).exists():
            os.symlink(target, sysbin / name)
    for blocked in FORBIDDEN_IN_SYSBIN:
        check(shutil.which(blocked, path=str(sysbin)) is None, f"隔离 sysbin 意外包含 {blocked}")
    (home / ".gitconfig").write_text(
        "[user]\n\tname = offline-user\n\temail = offline-user@example.invalid\n[init]\n\tdefaultBranch = main\n",
        encoding="utf-8",
    )
    env = {
        "PATH": str(sysbin),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "GIT_CONFIG_GLOBAL": str(home / ".gitconfig"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "CLAUDE_CONFIG_DIR": str(home / ".claude"),
        "CODEX_HOME": str(home / ".codex"),
        "DSH_HOME": str(home / ".dsh"),
        "SHELL": "/bin/bash",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "AIGIT_INSTALL_ROOT": str(prefix),
        "AIGIT_NO_SERVICE": "1",
        "AIGIT_AGENT_HOME": str(root / "agent"),
        "AIGIT_RELEASE_DIR": str(releases),
        "TMPDIR": str(root / "tmp"),
    }
    (root / "tmp").mkdir()
    return home, prefix, releases, sysbin, env


def environment_without_tool(env: dict[str, str], sysbin: Path, root: Path, tool: str) -> dict[str, str]:
    no_tool = root / f"sysbin-without-{tool}"
    no_tool.mkdir()
    for entry in sysbin.iterdir():
        if entry.name != tool:
            os.symlink(entry.resolve(), no_tool / entry.name)
    return dict(env, PATH=str(no_tool))


def check_preland_scripts(root: Path, env: dict[str, str]) -> None:
    rustfmt_script = REPO_ROOT / ".aigit" / "checks" / "rustfmt.sh"
    missing_rustfmt_env = dict(env, HOME=str(root / "no-rustfmt-home"))
    (root / "no-rustfmt-home").mkdir()
    result = run(["sh", str(rustfmt_script)], root, missing_rustfmt_env,
                 inp=json.dumps({"kind": "land"}), ok=False)
    try:
        reply = json.loads(result.stdout)
    except json.JSONDecodeError as err:
        raise WalkthroughError(f"缺少 rustfmt 时未返回 JSON：{result.stdout!r} {result.stderr!r}") from err
    check(result.returncode == 0 and reply.get("decision") == "deny" and reply.get("infra") is True,
          f"缺少 rustfmt 应以环境故障拒绝，而不是放行：{reply} {result.stderr}")

    repo = root / "buildcheck-repo"
    repo.mkdir()
    run(["git", "init", "-q", "-b", "main"], repo, env)
    (repo / "Cargo.toml").write_text(
        '[package]\nname = "sample"\nversion = "0.1.0"\nedition = "2024"\n', encoding="utf-8"
    )
    (repo / "src").mkdir()
    (repo / "src/lib.rs").write_text("pub fn value() -> i32 { 1 }\n", encoding="utf-8")
    (repo / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
    run(["git", "add", "."], repo, env)
    run(["git", "commit", "-qm", "base"], repo, env)
    base = run(["git", "rev-parse", "HEAD"], repo, env).stdout.strip()

    # The author's version compiles. The merged candidate adds a caller that
    # still expects the old return type, so only checking `version` misses it.
    (repo / "src/lib.rs").write_text("pub fn value() -> bool { true }\n", encoding="utf-8")
    run(["git", "add", "src/lib.rs"], repo, env)
    run(["git", "commit", "-qm", "version"], repo, env)
    version = run(["git", "rev-parse", "HEAD"], repo, env).stdout.strip()
    (repo / "src/main.rs").write_text("fn main() { let _: i32 = sample::value(); }\n", encoding="utf-8")
    run(["git", "add", "src/main.rs"], repo, env)
    run(["git", "commit", "-qm", "merged candidate"], repo, env)
    candidate = run(["git", "rev-parse", "HEAD"], repo, env).stdout.strip()
    data = repo / ".git" / "aigit"
    data.mkdir()
    build_env = dict(env, AIGIT_DIR=str(data), GIT_DIR=str(repo / ".git"))
    buildcheck = REPO_ROOT / ".aigit" / "checks" / "buildcheck.sh"

    def run_buildcheck(checked_candidate: str) -> dict:
        request = {"kind": "land", "main": base, "version": version, "candidate": checked_candidate}
        checked = run(["sh", str(buildcheck)], repo, build_env, inp=json.dumps(request), ok=False)
        try:
            return json.loads(checked.stdout)
        except json.JSONDecodeError as err:
            raise WalkthroughError(
                f"合并候选编译检查未返回 JSON：{checked.stdout!r} {checked.stderr!r}"
            ) from err

    version_reply = run_buildcheck(version)
    check(version_reply.get("decision") == "allow",
          f"作者版本应能通过编译检查：{version_reply}")
    build_reply = run_buildcheck(candidate)
    check(build_reply.get("decision") == "deny"
          and build_reply.get("about", "candidate") == "candidate",
          f"编译检查必须拒绝不能编译的合并候选：{build_reply}")
    check(any("src/main.rs" in path for path in build_reply.get("paths", [])),
          f"编译拒绝应指出合并候选中的文件：{build_reply}")


def check_codex_package(package_dir: Path) -> None:
    program = package_dir / "bin" / "aigit-agent-hook"
    check(program.is_file() and os.access(program, os.X_OK), f"缺少可执行程序 {program}")
    template = package_dir / "hosts/codex"
    check((template / "hooks/wsl_bridge.py").is_file(), "安装包缺少 Codex WSL 转接脚本")
    for name in (".codex-plugin/plugin.json", ".agents/plugins/marketplace.json", "hooks/hooks.json"):
        check((template / name).is_file(), f"安装包缺少 hosts/codex/{name}")
    hooks = json.loads((template / "hooks/hooks.json").read_text(encoding="utf-8"))
    expected = {
        "SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse",
        "PermissionRequest", "PreModelRequest", "SubagentStart",
        "SubagentStop", "Stop", "Interrupt", "SessionEnd",
    }
    check(set(hooks.get("hooks", {})) == expected, f"Codex hook 事件不完整：{hooks}")
    for event, groups in hooks["hooks"].items():
        check(len(groups) == 1 and len(groups[0].get("hooks", [])) == 1, f"Codex hook 重复或缺失：{event}")
        hook = groups[0]["hooks"][0]
        check(hook.get("type") == "command" and hook.get("command") == "aigit-agent-hook codex",
              f"Codex hook 路径不符：{event} -> {hook}")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def build_local_archive(bin_dir: Path, out_dir: Path, ver: str, target: str, bins: tuple[str, ...], write_sha: bool = True) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    pkg_root = f"aigit-{ver}-{target}"
    archive = out_dir / f"{pkg_root}.tar.gz"
    stage = Path(tempfile.mkdtemp(prefix=f"stage-{ver}-", dir=str(out_dir.parent)))
    try:
        pkg_dir = stage / pkg_root
        raw = stage / "raw"
        raw.mkdir()
        for name in bins:
            shutil.copy2(bin_dir / name, raw / name)
        info = json.loads(subprocess.check_output([bin_dir / "aigit", "--version", "--json"]))
        build_bundle(REPO_ROOT, raw, pkg_dir, ver, target, "macos" if sys.platform == "darwin" else "linux",
                     "", info["commit"], str(int(info["dirty"])), info["version"])
        with tarfile.open(archive, "w:gz", compresslevel=1) as tf:
            tf.add(pkg_dir, arcname=pkg_root)
    finally:
        shutil.rmtree(stage, ignore_errors=True)
    if write_sha:
        digest = sha256_file(archive)
        (out_dir / f"{archive.name}.sha256").write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
    return archive


def wait_setup_events(repo: Path, env: dict[str, str]) -> None:
    deadline = time.monotonic() + 20.0
    while True:
        _, pr = run_json(["aigit", "-C", str(repo), "plugin", "run", "--json"], repo, env, ok=False)
        _, ls = run_json(["aigit", "-C", str(repo), "plugin", "ls", "--json"], repo, env)
        setup_sub = next(
            (p for p in ls.get("plugins", []) if p.get("name") == "setup" and p.get("point") == "on-event"),
            None,
        )
        if not pr.get("running") and (setup_sub is None or setup_sub.get("behind") == 0 or setup_sub.get("failed") is not None):
            return
        check(time.monotonic() < deadline, f"等待 setup on-event 超时：{setup_sub}")
        time.sleep(0.1)


def init_sample_repo(repo: Path, env: dict[str, str], files: dict[str, str]) -> None:
    repo.mkdir(parents=True)
    run(["git", "init", "-q", "-b", "main"], repo, env)
    for rel, text in files.items():
        p = repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    run(["git", "add", "."], repo, env)
    run(["git", "commit", "-qm", "initial commit"], repo, env)


def active(prefix: Path, name: str = "core") -> Path:
    directory = prefix / "core" if name == "core" else prefix / "plugins" / name
    version = json.loads((directory / "current.json").read_text())["history"][-1]
    return directory / version


def stage_install_and_failures(root: Path, home: Path, prefix: Path, releases: Path, sysbin: Path, bin_dir: Path, target: str, base_env: dict[str, str]) -> tuple[dict[str, str], Path]:
    build_local_archive(bin_dir, releases / OLD_VER, OLD_VER, target, BASE_BINS)
    cur_archive = build_local_archive(bin_dir, releases / CUR_VER, CUR_VER, target, ALL_CUR_BINS)
    bad_archive = build_local_archive(bin_dir, root / "bad-archives", CUR_VER, target, BASE_BINS, write_sha=False)

    # 真实失败对照（绝不绕过 install.sh）：目录不存在、缺校验文件、摘要不符、未安装先退回
    no_rel_env = dict(base_env, AIGIT_RELEASE_DIR=str(root / "missing-releases"))
    r_miss = run(["sh", str(INSTALL_SH), "--install-dir", str(prefix)], root, no_rel_env, ok=False)
    check(r_miss.returncode != 0 and "package.sh" in r_miss.stderr, f"缺少发行目录应明确报错：{r_miss.stderr}")
    r_nosha = run(["sh", str(INSTALL_SH), "--from", str(bad_archive), "--install-dir", str(prefix)], root, base_env, ok=False)
    check(r_nosha.returncode != 0 and "sha256" in r_nosha.stderr.lower(), f"缺少 .sha256 应拒绝安装：{r_nosha.stderr}")
    r_badsha = run(["sh", str(INSTALL_SH), "--from", str(cur_archive), "--sha256", "0" * 64, "--install-dir", str(prefix)], root, base_env, ok=False)
    check(r_badsha.returncode != 0 and "校验不通过" in r_badsha.stderr, f"SHA256 不符应拒绝安装：{r_badsha.stderr}")
    r_rb0 = run(["sh", str(INSTALL_SH), "--rollback", "--install-dir", str(prefix)], root, base_env, ok=False)
    check(r_rb0.returncode != 0, f"未安装前 --rollback 必须失败：{r_rb0.stdout}{r_rb0.stderr}")
    check(not prefix.exists(), f"失败对照不应创建安装目录：{prefix}")

    # 预演只读 -> 首次安装第一版（--no-modify-path） -> 默认按 SemVer 自动升级到第二版
    r_dry = run(["sh", str(INSTALL_SH), "--version", OLD_VER, "--install-dir", str(prefix), "--dry-run"], root, base_env)
    check("[dry-run]" in r_dry.stdout and not prefix.exists(), f"--dry-run 不应写入磁盘：{r_dry.stdout}")
    missing_find_env = environment_without_tool(base_env, sysbin, root, "find")
    r_no_find = run(["sh", str(INSTALL_SH), "--version", OLD_VER, "--install-dir", str(prefix), "--no-modify-path"],
                    root, missing_find_env)
    skills_dir = home / ".agents" / "skills" / "aigit"
    check((skills_dir / "SKILL.md").is_file(), f"技能同步应独立于 find：{r_no_find.stdout}")
    run(["sh", str(INSTALL_SH), "--version", OLD_VER, "--install-dir", str(prefix), "--no-modify-path"], root, base_env)
    check(active(prefix).name == OLD_VER, "首次安装 核心应切到第一版")
    check(all(not (prefix / "bin" / binary).exists() for binary in EXTRA_CUR_BINS),
          "第一版包不应含新版新增程序")
    check(not (home / ".bashrc").exists() and not (home / ".profile").exists(), "--no-modify-path 不应改写启动文件")
    for h in ("agy", "claude", "codex", "dsh"):
        check((active(prefix, "agent") / "hosts" / h).is_dir(), f"安装包缺少 hosts/{h}")
    check((active(prefix) / "skills" / "aigit" / "SKILL.md").is_file(), "安装包缺少 skills/aigit/SKILL.md")
    check((home / ".agents" / "skills" / "aigit" / "SKILL.md").is_file(), "install.sh 未安装全局技能到 ~/.agents/skills/aigit/SKILL.md")
    skill_marker = home / ".agents" / "skills" / "aigit" / ".aigit-managed"
    expected_manifest = tree_sha256(SKILLS_SRC / "aigit") + "\n"
    check(skill_marker.read_text(encoding="utf-8") == expected_manifest,
          f"技能受管摘要必须包含真实 SHA256，不能是空值：{skill_marker.read_text(encoding='utf-8')!r}")
    check_codex_package(active(prefix, "agent"))

    run(["sh", str(INSTALL_SH), "--install-dir", str(prefix)], root, base_env)
    check(active(prefix).name == CUR_VER, "无参重跑应按 SemVer 升级到第二版")
    check(all((prefix / "bin" / binary).is_file() for binary in EXTRA_CUR_BINS),
          "升级到第二版后应出现新版新增程序")
    check_codex_package(active(prefix, "agent"))
    bin_marker = str(prefix / "bin")
    for rc in (home / ".bashrc", home / ".profile"):
        lines = [ln for ln in rc.read_text(encoding="utf-8").splitlines() if bin_marker in ln]
        check(len(lines) == 1, f"{rc.name} 应只写 1 行 PATH，实际 {len(lines)} 行")

    installed_env = dict(base_env, PATH=f"{prefix / 'bin'}{os.pathsep}{sysbin}")
    _, ver_json = run_json(["aigit", "--version", "--json"], root, installed_env)
    check(ver_json.get("ok") is True and ver_json.get("name") == "aigit", f"已装 aigit --version 异常：{ver_json}")
    _, agent = run_json(["aigit-agent", "--version", "--json"], root, installed_env)
    check(agent.get("name") == "aigit-agent" and agent.get("version") == ver_json["version"],
          f"底座版本不符：{agent}")
    for program in ("aigit-agent-hook", "aigit-agent-scripts"):
        _, info = run_json([program, "-V", "--json"], root, installed_env)
        check(info == dict(agent, name=program), f"{program} 与底座版本不符：{info}")
        text = run([program, "--version"], root, installed_env).stdout
        check(text.startswith(f"{program} {agent['version']} ("), f"{program} 版本异常：{text}")
    _, platform_ver = run_json(["aigit", "platform", "--version", "--json"], root, installed_env)
    check(platform_ver.get("ok") is True and platform_ver.get("name") == "aigit-platform",
          f"未接入仓库时应能直接运行已安装的 aigit platform：{platform_ver}")
    _, review_ver = run_json(["aigit", "review", "--version", "--json"], root, installed_env)
    check(review_ver.get("ok") is True and review_ver.get("name") == "aigit-review",
          f"未接入仓库时应能直接运行已安装的 aigit review 版本查询，实际返回 {review_ver}")
    return installed_env, cur_archive


def check_unsupported_center(root: Path, env: dict[str, str]) -> None:
    repo = root / "unsupported"
    run(["git", "init", "-q", "-b", "main", str(repo)], root, env)
    run(["git", "config", "aigit-setup.role", "local"], repo, env)
    data = repo / ".git" / "aigit"
    data.mkdir()
    db = sqlite3.connect(data / "state.db")
    try:
        db.executescript("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);"
                         "INSERT INTO meta VALUES ('format', 'future');")
    finally:
        db.close()
    (repo / "uncommitted.txt").write_text("keep\n", encoding="utf-8")

    def snapshot() -> dict[Path, bytes]:
        return {p: p.read_bytes() for p in repo.rglob("*") if p.is_file()}

    before = snapshot()
    for args in (["init"], ["setup", "--dry-run"], ["setup"], ["setup", "--check"],
                 ["setup", "--host", "demo"], ["setup", "--remove"]):
        code, response = run_json(["aigit", "--json", *args], repo, env, ok=False)
        error = response.get("center", response).get("error")
        check(code != 0 and error == "format", f"{args} 应明确拒绝未知格式：{response}")
        # 报错会新建诊断日志。原有文件（包括已有日志）必须逐字节保留。
        after = snapshot()
        added = after.keys() - before.keys()
        logs = {data / "log" / f"aigit-setup.{ext}" for ext in ("lock", "jsonl", "repeats.json")}
        check(added <= logs and all(after.get(path) == content for path, content in before.items()),
              f"{args} 拒绝格式后改动了仓库，新增文件 {added}")
    _, purge = run_json(["aigit", "--json", "setup", "--remove", "--purge"], repo, env)
    check(purge.get("ok") is True and not data.exists(), f"setup --remove --purge 应清除未知格式中心：{purge}")
    check((repo / "uncommitted.txt").read_text(encoding="utf-8") == "keep\n",
          "setup --remove --purge 不应改动工作树里的未提交文件")


def stage_two_workdirs_and_skills(root: Path, env: dict[str, str]) -> tuple[Path, Path, Path]:
    repo, wt1, wt2 = root / "repo-a", root / "wt1", root / "wt2"
    init_sample_repo(repo, env, {"README.md": "hello\n", "app.txt": "line 1\nline 2\n"})

    # 无宿主环境下 setup 预演、安装、幂等重跑与检查
    _, dry = run_json(["aigit", "-C", str(repo), "setup", "--dry-run", "--json"], repo, env)
    check(dry.get("ok") is True and not (repo / ".git" / "aigit").exists(), f"setup --dry-run 不应建中心：{dry}")
    _, ins1 = run_json(["aigit", "-C", str(repo), "setup", "--json"], repo, env)
    check(ins1.get("ok") is True and ins1.get("role") == "local" and ins1.get("changed") is True, f"首次 setup 失败：{ins1}")
    _, ins2 = run_json(["aigit", "-C", str(repo), "setup", "--json"], repo, env)
    check(ins2.get("ok") is True and ins2.get("changed") is False, f"二次 setup 应幂等：{ins2}")
    _, chk = run_json(["aigit", "-C", str(repo), "setup", "--check", "--json"], repo, env)
    check(chk.get("ok") is True and chk.get("versions", {}).get("consistent") is True, f"setup --check 失败：{chk}")
    ticks = run(["git", "config", "--local", "--get-all", "aigit.daemon.agent"], repo, env)
    check(ticks.stdout.splitlines() == ["v1"], f"底座的后台登记异常：{ticks.stdout}")
    run(["aigit-agent", "_tick"], repo / ".git", env)
    _, points = run_json(["aigit", "plugin", "ls", "--json"], repo, env)
    agent = [p["events"] for p in points["plugins"] if p["name"] == "agent" and p["point"] == "on-event"]
    check(len(agent) == 1 and sorted(agent[0]) == ["canceled", "landed", "noop", "rejected", "reverted"],
          f"默认安装应登记五种内核事件：{agent}")
    for name in ("agent", "autoland", "notice", "delivery", "run", "who"):
        _, status = run_json(["aigit", name, "status", "--json"], repo, env)
        check(status.get("installed") is True, f"默认安装缺少 {name}：{status}")
    exclude_text = (repo / ".git" / "info" / "exclude").read_text(encoding="utf-8") if (repo / ".git" / "info" / "exclude").is_file() else ""
    check("# aigit-setup start" not in exclude_text, f"无宿主不应写入 setup 忽略块：{exclude_text}")

    # 接入两个工作目录 wt1 与 wt2
    for wt in (wt1, wt2):
        _, conn = run_json(["aigit", "-C", str(repo), "connect", str(wt), "--json"], repo, env)
        check(conn.get("ok") is True and wt.is_dir(), f"connect {wt.name} 失败：{conn}")
    wait_setup_events(repo, env)
    _, dirs = run_json(["aigit", "-C", str(repo), "dirs", "--json"], repo, env)
    dir_set = {os.path.realpath(d["dir"]) for d in dirs.get("dirs", []) if "dir" in d}
    check({os.path.realpath(wt1), os.path.realpath(wt2)}.issubset(dir_set), f"dirs 未包含两工作目录：{dirs}")

    # 无宿主下新建 .agents/skills/demo/SKILL.md：Git 与 publish 均可见
    skill_rel = ".agents/skills/demo/SKILL.md"
    (wt2 / skill_rel).parent.mkdir(parents=True, exist_ok=True)
    (wt2 / skill_rel).write_text("# Demo Skill\n", encoding="utf-8")
    ign = run(["git", "-C", str(wt2), "check-ignore", "-q", "--", skill_rel], wt2, env, ok=False)
    check(ign.returncode != 0, f"无宿主时 {skill_rel} 不应被 git 忽略")
    gst = run(["git", "-C", str(wt2), "status", "--porcelain", "--untracked-files=all"], wt2, env).stdout
    check(skill_rel in gst, f"git status 应看见 {skill_rel}：{gst}")

    # 两工作目录并行编辑、冲突早发现、落地与撤回
    (wt2 / "app.txt").write_text("from wt2\nline 2\n", encoding="utf-8")
    _, pub_w = run_json(["aigit", "-C", str(wt2), "publish", "--json"], wt2, env)
    pub_oid = pub_w.get("published")
    check(pub_w.get("ok") is True and isinstance(pub_oid, str), f"wt2 publish 失败：{pub_w}")
    tree_files = run(["git", "-C", str(wt2), "ls-tree", "-r", "--name-only", pub_oid], wt2, env).stdout.splitlines()
    check(skill_rel in tree_files, f"publish 快照应包含 {skill_rel}：{tree_files}")

    (wt1 / "app.txt").write_text("from wt1\nline 2\n", encoding="utf-8")
    run_json(["aigit", "-C", str(wt1), "publish", "--json"], wt1, env)
    _, st = run_json(["aigit", "-C", str(wt1), "status", "--no-plugins", "--json"], wt1, env)
    conflicts = st.get("status", {}).get("conflicts", [])
    check(any("app.txt" in c.get("paths", []) for c in conflicts), f"两目录同改 app.txt 应早发现冲突：{conflicts}")

    _, landed = run_json(["aigit", "-C", str(wt2), "land", "-m", "land wt2 skill and app", "--json"], wt2, env)
    land_oid = landed.get("entry", {}).get("candidate")
    check(landed.get("ok") is True and landed.get("entry", {}).get("state") == "landed" and land_oid, f"wt2 落地失败：{landed}")
    check("from wt2" in run(["git", "-C", str(repo), "show", f"{land_oid}:app.txt"], repo, env).stdout, "主干未含 wt2 修改")
    check("from wt2" in (repo / "app.txt").read_text(encoding="utf-8"), "主检出 main 分支未随落地对齐")

    _, rev = run_json(["aigit", "-C", str(wt2), "revert", land_oid, "--json"], wt2, env)
    rev_oid = rev.get("entry", {}).get("candidate")
    check(rev.get("ok") is True and rev.get("entry", {}).get("state") == "landed" and rev_oid, f"撤回落地失败：{rev}")
    check("line 1" in run(["git", "-C", str(repo), "show", f"{rev_oid}:app.txt"], repo, env).stdout, "撤回后主干应恢复 app.txt")
    check("line 1" in (repo / "app.txt").read_text(encoding="utf-8"), "撤回后主检出 main 应恢复 app.txt")
    run_json(["aigit", "-C", str(wt1), "abandon", "--json"], wt1, env)
    run_json(["aigit", "-C", str(wt1), "sync", "--json"], wt1, env)
    return repo, wt1, wt2


def stage_mount_standalone_demo(root: Path, repo: Path, wt1: Path, wt2: Path, adapter_src: Path, env: dict[str, str]) -> Path:
    ext_dir = root / "ext-hosts"
    ext_dir.mkdir()
    demo_bin = ext_dir / "aigit-agent-demo"
    shutil.copy2(adapter_src, demo_bin)
    demo_bin.chmod(0o755)
    pkg_src = adapter_src.parent / "demo_host"
    if pkg_src.is_dir():
        shutil.copytree(pkg_src, ext_dir / "demo_host", ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))

    # 失败对照：未登记时 --host demo 必须明确拒绝
    rc_unreg, unreg = run_json(["aigit", "-C", str(repo), "setup", "--host", "demo", "--project", "--json"], repo, env, ok=False)
    check(rc_unreg != 0 and unreg.get("error") == "host_not_registered", f"未登记 demo 应报 host_not_registered：{unreg}")

    # 显式登记独立适配器 -> 单家预演 -> 整套 setup 安装 -> 幂等检查 -> 最小 hook 连通
    run(["git", "-C", str(repo), "config", "--local", "aigit-agent.host.demo.path", str(demo_bin)], repo, env)
    _, dry = run_json(["aigit", "-C", str(repo), "setup", "--host", "demo", "--project", "--dry-run", "--json"], repo, env)
    check(dry.get("ok") is True and all(not (d / ".demo-host").exists() for d in (repo, wt1, wt2)), f"demo 预演不应写盘：{dry}")
    _, ins = run_json(["aigit", "-C", str(repo), "setup", "--project", "--json"], repo, env)
    check(ins.get("ok") is True, f"接入 demo 后 setup 失败：{ins}")
    for d in (repo, wt1, wt2):
        cfg = json.loads((d / ".demo-host" / "aigit-agent.json").read_text(encoding="utf-8"))
        check(cfg.get("program") == str(demo_bin), f"{d} 的 demo 配置未指向绝对路径：{cfg}")
    _, rerun = run_json(["aigit", "-C", str(repo), "setup", "--host", "demo", "--project", "--json"], repo, env)
    check(rerun.get("ok") is True and rerun.get("changed") is False, f"demo 重跑应幂等：{rerun}")
    _, chk = run_json(["aigit", "-C", str(repo), "setup", "--project", "--check", "--json"], repo, env)
    demo_entry = next((h for h in chk.get("hosts", []) if h.get("name") == "demo"), None)
    check(chk.get("ok") is True and demo_entry and demo_entry.get("external") is True and demo_entry.get("installed") is True, f"check 未报出外部 demo：{chk}")

    # 最小真实连通确认（不重复 demo 自身单测矩阵）
    run([str(demo_bin), "hook", "session_start"], wt2, env, inp=json.dumps({
        "hook": "session_start", "session": "walk-s1", "cwd": str(wt2), "source": "startup",
    }))
    _, ag_st = run_json(["aigit", "agent", "sessions", "--json"], wt2, env)
    wt2_real = os.path.realpath(wt2)
    matched = [d for d in ag_st["sessions"] if os.path.realpath(d["dir"]) == wt2_real]
    check([d["session"] for d in matched] == ["demo/walk-s1"], f"已装 aigit-agent 未记录 demo 会话：{ag_st}")

    # 保留手编配置与用户文件 + 单家卸载对照
    user_note = wt2 / ".demo-host" / "user-note.txt"
    user_note.write_text("keep-demo-note\n", encoding="utf-8")
    edited_cfg = wt1 / ".demo-host" / "aigit-agent.json"
    edited_text = '{"managed_by":"aigit-agent-demo","user_custom":true}\n'
    edited_cfg.write_text(edited_text, encoding="utf-8")
    rc_ow, ow = run_json(["aigit", "-C", str(repo), "setup", "--host", "demo", "--project", "--json"], repo, env, ok=False)
    check(rc_ow != 0 and edited_cfg.read_text(encoding="utf-8") == edited_text, f"demo 不得覆盖手编配置：{ow}")
    _, rm_dry = run_json(["aigit", "-C", str(repo), "setup", "--remove", "--host", "demo", "--project", "--dry-run", "--json"], repo, env)
    check(rm_dry.get("ok") is True and (wt2 / ".demo-host" / "aigit-agent.json").is_file(), f"卸载预演不应删除文件：{rm_dry}")
    _, rm = run_json(["aigit", "-C", str(repo), "setup", "--remove", "--host", "demo", "--project", "--json"], repo, env)
    check(rm.get("ok") is True and not (wt2 / ".demo-host" / "aigit-agent.json").exists(), f"单家卸载未清理 wt2 独占文件：{rm}")
    check(user_note.read_text(encoding="utf-8") == "keep-demo-note\n", "单家卸载不应删同目录用户文件")
    check(edited_cfg.read_text(encoding="utf-8") == edited_text, "单家卸载必须保留手编配置")
    reg = run(["git", "-C", str(repo), "config", "--local", "--get", "aigit-agent.host.demo.path"], repo, env).stdout.strip()
    check(reg == str(demo_bin), f"单家卸载不应清除用户登记：{reg}")
    _, ag_after = run_json(["aigit", "-C", str(repo), "agent", "status", "--json"], repo, env)
    check(ag_after.get("installed") is True, f"单家卸载不应撤掉仓库级 agent 插件：{ag_after}")

    # 清理手编冲突后重新装回 demo，供后续退回阶段验证 --check
    edited_cfg.unlink()
    _, reinstall_demo = run_json(["aigit", "-C", str(repo), "setup", "--host", "demo", "--project", "--json"], repo, env)
    check(reinstall_demo.get("ok") is True, f"重新接入 demo 失败：{reinstall_demo}")
    return demo_bin


def write_offline_mock_hosts(fakehost: Path, expected_hosts_dir: Path, log_file: Path) -> None:
    fakehost.mkdir(parents=True)
    claude = fakehost / "claude"
    claude.write_text(f"""#!{sys.executable}
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
f = Path(".claude/settings.json")
if args[:2] == ["plugin", "list"]:
    if f.is_file():
        d = json.loads(f.read_text(encoding="utf-8"))
        if d.get("enabledPlugins", {{}}).get("aigit-agent@aigit") is True:
            print(json.dumps([{{"id": "aigit-agent@aigit", "scope": "project", "enabled": True, "projectPath": os.getcwd()}}]))
            sys.exit(0)
    print("[]")
elif args[:2] == ["plugin", "install"]:
    mp = args[args.index("--marketplace") + 1] if "--marketplace" in args else ""
    Path({str(log_file)!r}).write_text(mp + "\\n", encoding="utf-8")
    f.parent.mkdir(parents=True, exist_ok=True)
    d = json.loads(f.read_text(encoding="utf-8")) if f.is_file() else {{}}
    d.setdefault("enabledPlugins", {{}})["aigit-agent@aigit"] = True
    f.write_text(json.dumps(d, separators=(",", ":")) + "\\n", encoding="utf-8")
    print('{{"outcome":"ok"}}')
elif args[:2] == ["plugin", "uninstall"]:
    if f.is_file():
        d = json.loads(f.read_text(encoding="utf-8"))
        ep = d.get("enabledPlugins")
        if isinstance(ep, dict):
            ep.pop("aigit-agent@aigit", None)
        f.write_text(json.dumps(d, separators=(",", ":")) + "\\n", encoding="utf-8")
    print('{{"outcome":"ok"}}')
else:
    sys.exit(1)
""", encoding="utf-8")
    claude.chmod(0o755)
    codex = fakehost / "codex"
    shutil.copyfile(REPO_ROOT / "aigit-plus/aigit-setup/tests/common/codex.py", codex)
    codex.chmod(0o755)
    agy = fakehost / "agy"
    agy.write_text("#!/bin/sh\necho '[]'\n", encoding="utf-8")
    agy.chmod(0o755)
    check(expected_hosts_dir.is_dir(), f"缺少安装包宿主目录：{expected_hosts_dir}")


def check_codex_setup(repo: Path, package: Path, env: dict[str, str], log: Path) -> None:
    home = Path(env["CODEX_HOME"])
    market = home / "aigit-marketplace"
    key = ["git", "config", "--local", "--get", "aigit-agent.host.codex.path"]
    setup = ["aigit", "setup", "--host", "codex", "--global", "--json"]
    run_json([*setup, "--dry-run"], repo, env)
    check(run(key, repo, env, ok=False).returncode == 1, "项目接入或全局预演提前登记了 Codex")
    check(not log.exists() and not home.exists(), "项目接入、新目录或预演调用了 Codex 或写入了全局目录")

    run_json(setup, repo, env)
    registered = run(key, repo, env).stdout.strip()
    adapter = package / "bin/aigit-agent-hook"
    check(Path(registered).is_absolute() and adapter.samefile(registered), f"Codex 登记程序不符：{registered}")
    template = package / "hosts/codex"
    manifest = json.loads((template / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))
    cache = home / "plugins/cache/aigit/aigit-agent" / manifest["version"]
    expected = json.loads((template / "hooks/hooks.json").read_text(encoding="utf-8"))
    for directory in (market, cache):
        for name in (".codex-plugin/plugin.json", ".agents/plugins/marketplace.json"):
            file = directory / name
            check(file.is_file() and file.read_bytes() == (template / name).read_bytes(), f"Codex 清单不符：{file}")
        installed = json.loads((directory / "hooks/hooks.json").read_text(encoding="utf-8"))
        for event, groups in installed["hooks"].items():
            hook = groups[0]["hooks"][0]
            check(shlex.split(hook["command"]) == [registered, "codex"], f"{event} 未调用登记程序：{hook}")
            hook["command"] = "aigit-agent-hook codex"
        check(installed == expected, f"Codex 事件或过滤规则与安装包不符：{directory}")

    _, report = run_json([*setup, "--check"], repo, env)
    hosts = [h for h in report["hosts"] if h["name"] == "codex"]
    check(len(hosts) == 1 and hosts[0]["installed"] and hosts[0]["scope"] == "global"
          and hosts[0]["supports_project"] is False, f"Codex 接入范围不符：{hosts}")
    run_json([*setup, "--remove", "--dry-run"], repo, env)
    run_json([*setup, "--remove"], repo, env)
    check(not market.exists() and not cache.exists(), "全局卸载后仍有 Codex 市场或缓存")
    calls = log.read_text(encoding="utf-8").splitlines()
    check(calls == [
        f"plugin marketplace add {market}",
        "plugin add aigit-agent@aigit --json",
        "plugin remove aigit-agent@aigit --json",
        "plugin marketplace remove aigit",
    ], f"Codex 调用多余或缺失：{calls}")


def stage_hand_edited_config_and_prune(root: Path, prefix: Path, sysbin: Path, base_env: dict[str, str]) -> None:
    # The shared Codex fixture expects <home>/bin/codex and records calls under <home>.
    home = Path(base_env["HOME"])
    fakehost, mp_log = home / "bin", root / "claude-marketplace.log"
    write_offline_mock_hosts(fakehost, active(prefix, "agent") / "hosts", mp_log)
    host_env = dict(base_env, PATH=f"{prefix / 'bin'}{os.pathsep}{fakehost}{os.pathsep}{sysbin}")
    repo, wt_pure, wt_edited = root / "repo-hosts", root / "wt-pure", root / "wt-edited"
    init_sample_repo(repo, host_env, {"README.md": "hosts\n"})

    _, ins = run_json(["aigit", "-C", str(repo), "setup", "--project", "--json"], repo, host_env)
    check(ins.get("ok") is True, f"隔离假宿主下 setup 失败：{ins}")
    _, report = run_json(["aigit", "setup", "--project", "--check", "--json"], repo, host_env)
    codex = [h for h in report["hosts"] if h["name"] == "codex"]
    check(len(codex) == 1 and codex[0]["ok"] and codex[0]["installed"] is False
          and codex[0]["supports_project"] is False and "全局" in (codex[0].get("note") or ""),
          f"项目检查应提示 Codex 仅支持全局安装：{codex}")
    used_mp = Path(mp_log.read_text(encoding="utf-8").strip())
    want_mp = Path(host_env["CLAUDE_CONFIG_DIR"]) / "aigit-marketplace"
    check(used_mp == want_mp, f"Claude 市场路径不符，实际 {used_mp}，期望 {want_mp}")
    template = active(prefix, "agent") / "hosts" / "claude"
    for name in (".claude-plugin/plugin.json", ".claude-plugin/marketplace.json"):
        check((used_mp / name).read_bytes() == (template / name).read_bytes(), f"市场清单与安装包不符 {name}")
    expected = json.loads((template / "hooks/hooks.json").read_text(encoding="utf-8"))
    installed = json.loads((used_mp / "hooks/hooks.json").read_text(encoding="utf-8"))
    adapter = active(prefix, "agent") / "bin/aigit-agent-hook"
    check(set(expected["hooks"]) == {
        "SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure",
        "PermissionRequest", "PostToolBatch", "Stop", "StopFailure", "SubagentStart", "SubagentStop", "SessionEnd",
    }, "Claude 原生事件不完整")
    for event in expected["hooks"]:
        hook = installed["hooks"][event][0]["hooks"][0]
        program, *args = shlex.split(hook["command"])
        check(Path(program).is_absolute() and adapter.samefile(program) and args == ["claude"],
              f"{event} 未通过安装的程序上报 Claude 事件 {hook}")
        hook["command"] = "aigit-agent-hook claude"
    check(installed == expected, "Claude 事件或过滤规则与安装包不符")

    for wt in (wt_pure, wt_edited):
        run_json(["aigit", "-C", str(repo), "connect", str(wt), "--json"], repo, host_env)
    wait_setup_events(repo, host_env)
    for wt in (wt_pure, wt_edited):
        check((wt / ".claude" / "settings.json").is_file(), f"dir_connected 应自动装好 {wt}/.claude/settings.json")
        check((wt / ".agents" / "plugins" / "aigit-agent" / "hooks.json").is_file(), f"dir_connected 应自动装好 {wt} agy 插件")

    # 即使有精确宿主忽略规则，用户技能仍可见
    skill = ".agents/skills/demo/SKILL.md"
    (repo / skill).parent.mkdir(parents=True, exist_ok=True)
    (repo / skill).write_text("# skill with hosts\n", encoding="utf-8")
    check(run(["git", "-C", str(repo), "check-ignore", "-q", "--", skill], repo, host_env, ok=False).returncode != 0, "精确忽略规则下技能仍应可见")

    # 在 wt-edited 手改配置并放置用户文件，wt-pure 保持纯生成
    mixed = '{"enabledPlugins":{"aigit-agent@aigit":true},"permissions":{"allow":["Bash(ls)"]}}\n'
    (wt_edited / ".claude" / "settings.json").write_text(mixed, encoding="utf-8")
    user_md = wt_edited / ".agents" / "plugins" / "aigit-agent" / "user-notes.md"
    user_md.write_text("keep-me\n", encoding="utf-8")

    expire = "now" if sys.platform.startswith("linux") else "0s"
    if sys.platform.startswith("linux"):
        _, pr_dry = run_json(["aigit", "-C", str(repo), "disk", "prune", "-n", "--expire", expire, "--json"], repo, host_env)
        by_name = {Path(d["dir"]).name: d for d in pr_dry.get("dirs", []) if "dir" in d}
        check("wt-pure" in by_name and "wt-edited" in by_name, f"prune -n 缺少目标目录：{pr_dry}")
        check(by_name["wt-pure"]["verdict"] == "prune", f"纯生成目录预演应可回收：{by_name['wt-pure']}")
        check(by_name["wt-edited"]["verdict"] == "keep" and by_name["wt-edited"]["reason"] == "generated_unproven", f"手改配置预演应保留：{by_name['wt-edited']}")
        unproven = {u.get("path"): u.get("why") for u in by_name["wt-edited"].get("unproven", []) if isinstance(u, dict)}
        check(unproven.get(".claude/settings.json") == "changed", f"手改配置应标为 changed：{by_name['wt-edited']}")
        check(unproven.get(".agents/plugins/aigit-agent/user-notes.md") == "unrecorded", f"额外用户文件应标为 unrecorded：{by_name['wt-edited']}")
        _, pr_real = run_json(["aigit", "-C", str(repo), "disk", "prune", "--expire", expire, "--json"], repo, host_env)
        by_real = {Path(d["dir"]).name: d for d in pr_real.get("dirs", []) if "dir" in d}
        check(by_real["wt-pure"]["pruned"] is True and not wt_pure.exists(), f"纯生成目录实跑应回收：{by_real['wt-pure']}")
        check(by_real["wt-edited"]["verdict"] == "keep" and wt_edited.exists(), f"手改配置实跑应保留：{by_real['wt-edited']}")
        check((wt_edited / ".claude" / "settings.json").read_text(encoding="utf-8") == mixed, "prune 不得改动或删掉手编配置")

    codex_log = home / "codex.log"
    check_codex_setup(repo, active(prefix, "agent"), host_env, codex_log)
    calls = codex_log.read_bytes()

    # 卸载：保留手编配置里的用户键和用户文件，清理从零创建的纯生成物
    _, rm = run_json(["aigit", "-C", str(repo), "setup", "--project", "--remove", "--json"], repo, host_env)
    check(rm.get("ok") is True, f"repo-hosts setup --remove 失败：{rm}")
    check(codex_log.read_bytes() == calls, "项目卸载调用了全局 Codex CLI")
    after_cfg = json.loads((wt_edited / ".claude" / "settings.json").read_text(encoding="utf-8"))
    check(after_cfg.get("permissions") == {"allow": ["Bash(ls)"]}, f"卸载后手编配置用户键丢失：{after_cfg}")
    check("aigit-agent@aigit" not in after_cfg.get("enabledPlugins", {}), f"卸载应去掉插件键：{after_cfg}")
    check(user_md.read_text(encoding="utf-8") == "keep-me\n", "卸载不应删掉插件目录里的用户文件")
    check(not (repo / ".claude").exists(), "未改动且从零创建的 repo-hosts/.claude 应已清理")


def stage_reinstall_and_rollback(root: Path, home: Path, prefix: Path, cur_archive: Path, repo_a: Path, demo_bin: Path, env: dict[str, str]) -> None:
    bin_marker = str(prefix / "bin")
    # 1. 同版本幂等重装 & --from + --force 覆盖重装
    r_same = run(["sh", str(INSTALL_SH)], root, env)
    check(active(prefix).name == CUR_VER, f"同版本重装应幂等：{r_same.stdout}")
    r_force = run(["sh", str(INSTALL_SH), "--from", str(cur_archive), "--force"], root, env)
    check(active(prefix).name == CUR_VER and all((prefix / "bin" / binary).is_file() for binary in EXTRA_CUR_BINS), f"--from --force 重装失败：{r_force.stdout}")

    # 2. --rollback 预演与实跑（从第二版退回第一版，换下新版新增程序，不删第二版目录）
    blocked = run(["sh", str(INSTALL_SH), "--rollback", "--dry-run"], root, env, ok=False)
    check(blocked.returncode != 0 and active(prefix).name == CUR_VER,
          "旧包缺少当前仓库正在使用的 web，退回应先停下")
    run_json(["aigit", "setup", "--project", "--skip", "web", "--json"], repo_a, env)
    r_rb_dry = run(["sh", str(INSTALL_SH), "--rollback", "--dry-run"], root, env)
    check("[预演]" in r_rb_dry.stdout and active(prefix).name == CUR_VER, f"--rollback --dry-run 不应切换：{r_rb_dry.stdout}")
    r_rb = run(["sh", str(INSTALL_SH), "--rollback"], root, env)
    check(active(prefix).name == OLD_VER, f"退回后 核心应切到 {OLD_VER}：{r_rb.stdout}")
    check((prefix / "bin/aigit").samefile(active(prefix) / "bin/aigit"), "退回后核心入口不符")
    check(all(not (prefix / "bin" / binary).exists() for binary in EXTRA_CUR_BINS), "退回后仍残留新版入口")
    check(not (prefix / "tx.json").exists(), "已回退的事务记录仍在")
    check((prefix / "core" / CUR_VER / "bin/aigit").is_file(), "退回应保留新版本目录")

    # 3. 退回后程序仍能正常检查并操作既有中心与 demo 登记
    _, chk_old = run_json(["aigit", "-C", str(repo_a), "setup", "--project", "--check", "--json"], repo_a, env)
    check(chk_old.get("ok") is True, f"退回第一版后既有仓库 setup --check 失败：{chk_old}")
    _, st_old = run_json(["aigit", "-C", str(repo_a), "status", "--no-plugins", "--json"], repo_a, env)
    check(st_old.get("ok") is True, f"退回第一版后 aigit status 失败：{st_old}")

    # 4. 失败对照：没有更早版本时再次 --rollback 报错；随后 --version第二版直接切回
    r_rb2 = run(["sh", str(INSTALL_SH), "--rollback"], root, env, ok=False)
    check(r_rb2.returncode != 0 and active(prefix).name == OLD_VER, f"无更早版本时 --rollback 应失败：{r_rb2.stderr}")
    r_back = run(["sh", str(INSTALL_SH), "--version", CUR_VER], root, env)
    check(active(prefix).name == CUR_VER, f"切回第二版失败：{r_back.stdout}")
    check(all((prefix / "bin" / binary).is_file() for binary in EXTRA_CUR_BINS),
          "切回第二版后新版新增程序应恢复")

    # 5. 旧版仍可供回退，启动文件无重复行，卸载保留 demo 登记与中心。
    check((prefix / "core" / OLD_VER).is_dir(), "切回新版后应保留旧版")
    for rc in (home / ".bashrc", home / ".profile"):
        lines = [ln for ln in rc.read_text(encoding="utf-8").splitlines() if bin_marker in ln]
        check(len(lines) == 1, f"重装与退回后 {rc.name} PATH 行重复：{lines}")
    _, full_rm = run_json(["aigit", "-C", str(repo_a), "setup", "--project", "--remove", "--json"], repo_a, env)
    check(full_rm.get("ok") is True and (repo_a / ".git" / "aigit").is_dir(), f"setup --remove 应成功且默认保留中心：{full_rm}")
    ticks = run(["git", "config", "--local", "--get-all", "aigit.daemon.agent"], repo_a, env, ok=False)
    check(ticks.returncode == 1, f"卸载后仍有后台登记：{ticks.stdout}")
    reg = run(["git", "-C", str(repo_a), "config", "--local", "--get", "aigit-agent.host.demo.path"], repo_a, env).stdout.strip()
    check(reg == str(demo_bin), f"全套 setup --remove 仍应保留用户登记：{reg}")


def resolve_bin_dir(opt: str | None) -> Path:
    if opt:
        return Path(opt).resolve()
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    return (Path(target_dir) / "debug" if target_dir else REPO_ROOT / "target" / "debug").resolve()


def stop_sandbox_service(root: Path) -> None:
    marker = root / "agent/run.json"
    if not marker.exists():
        return
    pid = json.loads(marker.read_text(encoding="utf-8"))["pid"]
    command = subprocess.run(["ps", "-p", str(pid), "-o", "command="], capture_output=True, text=True)
    if command.stdout.strip().startswith(str(root) + "/") and command.stdout.strip().endswith("/aigit-agent serve"):
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass


def main() -> int:
    ap = argparse.ArgumentParser(description="Offline new-user release walkthrough for aigit.")
    ap.add_argument("--bin-dir", help="Prebuilt binary directory (default: $CARGO_TARGET_DIR/debug or target/debug)")
    ap.add_argument("--adapter", default=str(DEFAULT_ADAPTER), help="Path to standalone aigit-agent-demo")
    ap.add_argument("--keep-temp", action="store_true", help="Keep temporary sandbox directory on exit")
    ap.add_argument("--json", dest="as_json", action="store_true", help="Emit JSON report")
    opts = ap.parse_args()

    bin_dir, adapter = resolve_bin_dir(opts.bin_dir), Path(opts.adapter).resolve()
    missing = [b for b in ALL_CUR_BINS if not ((bin_dir / b).is_file() and os.access(bin_dir / b, os.X_OK))]
    if missing:
        sys.stderr.write(f"walkthrough: {bin_dir} 缺少可执行文件：{', '.join(missing)}\n")
        return 2
    if not (adapter.is_file() and os.access(adapter, os.X_OK)):
        sys.stderr.write(f"walkthrough: 独立适配器不可执行或不存在：{adapter}\n")
        return 2

    target = detect_target()
    root = Path(tempfile.mkdtemp(prefix="aigit-release-walkthrough-")).resolve()
    steps: list[str] = []
    try:
        home, prefix, releases, sysbin, base_env = build_sandbox(root)
        check_preland_scripts(root, base_env)
        steps.append("preland_scripts_fail_closed_and_check_merged_candidate")
        installed_env, cur_archive = stage_install_and_failures(root, home, prefix, releases, sysbin, bin_dir, target, base_env)
        check_unsupported_center(root, installed_env)
        steps.append("install_failures_dry_run_upgrade_path")
        repo_a, wt1, wt2 = stage_two_workdirs_and_skills(root, installed_env)
        steps.append("two_workdirs_no_host_skills_conflict_land_revert")
        demo_bin = stage_mount_standalone_demo(root, repo_a, wt1, wt2, adapter, installed_env)
        steps.append("mount_standalone_demo_protect_hand_edited_and_uninstall")
        stage_hand_edited_config_and_prune(root, prefix, sysbin, base_env)
        steps.append("packaged_hosts_hand_edited_config_prune_and_remove")
        stage_reinstall_and_rollback(root, home, prefix, cur_archive, repo_a, demo_bin, installed_env)
        steps.append("reinstall_force_rollback_switch_back_and_full_remove")
    except WalkthroughError as err:
        report = {
            "ok": False, "target": target, "bin_dir": str(bin_dir), "steps": steps,
            "error": str(err), "proof_boundaries": PROOF_BOUNDARIES,
        }
        print(json.dumps(report, ensure_ascii=False, indent=2) if opts.as_json else f"walkthrough FAILED: {err}",
              file=sys.stdout if opts.as_json else sys.stderr)
        return 1
    finally:
        stop_sandbox_service(root)
        if opts.keep_temp:
            sys.stderr.write(f"walkthrough kept temp dir: {root}\n")
        else:
            shutil.rmtree(root, ignore_errors=True)

    report = {
        "ok": True, "target": target, "bin_dir": str(bin_dir),
        "versions": {"old": OLD_VER, "current": CUR_VER},
        "steps": steps, "proof_boundaries": PROOF_BOUNDARIES,
    }
    if opts.as_json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print(f"walkthrough OK ({len(steps)} stages, target={target}): {', '.join(steps)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
