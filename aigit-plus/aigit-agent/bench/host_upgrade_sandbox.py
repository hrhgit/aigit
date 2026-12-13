#!/usr/bin/env python3
"""Isolated release-layout sandbox, offline fake `agy`/`claude` shims & rollback guard.

Shared helper module for `host_upgrade.py` and `host_upgrade_project_hosts.py`.
Creates only ephemeral temp dirs & temp HOME, uses `install/{old,new}/{bin,hosts}` +
atomic `current` symlink (matching `release/install.sh`), never touches real HOME,
real git repos, real host clients, or network.
"""
from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

REQUIRED_BINS = ("aigit", "aigit-agent", "aigit-setup")
PROJECT_HOSTS = ("agy", "claude")
HOST_MANIFESTS = {
    "agy": ("plugin.json", "hooks.json"),
    "claude": (".claude-plugin/plugin.json",),
}
REPO_HOSTS_DIR = Path(__file__).resolve().parent.parent / "hosts"
KEEP_ENV = (
    "LC_ALL",
    "LANG",
    "TZ",
    "TERM",
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "AIGIT_NO_LIB",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "WINDIR",
)
PRECONDITION_HINT = (
    "验证条件：需在独立临时目录用 `git archive f743b07c4` 离线构建旧版及当前版 "
    "`aigit`/`aigit-agent`/`aigit-setup`，并提供含 `agy`/`claude` 的 `hosts/` 目录与支持符号链接的环境。"
)


class ProjectUsageError(ValueError):
    """Invalid CLI arguments or unsatisfied validation preconditions."""


class ProjectDrillError(RuntimeError):
    """Assertion failure during the offline rollback drill."""


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise ProjectDrillError(msg)


def exe_name(name: str) -> str:
    return f"{name}.exe" if os.name == "nt" else name


def probe_bin_dir(raw: str, label: str) -> tuple[Path, dict[str, str]]:
    """Validate `bin-dir` exists and every required binary is actually executable."""
    d = Path(raw).resolve()
    if not d.is_dir():
        raise ProjectUsageError(f"{label} 目录不存在：{d}\n{PRECONDITION_HINT}")
    versions: dict[str, str] = {}
    for name in REQUIRED_BINS:
        p = d / exe_name(name)
        if not (p.is_file() and os.access(p, os.X_OK)):
            raise ProjectUsageError(f"{label}/{exe_name(name)} 不存在或不可执行：{p}\n{PRECONDITION_HINT}")
        try:
            r = subprocess.run([str(p), "--version"], capture_output=True, text=True, timeout=10)
        except OSError as err:
            raise ProjectUsageError(f"无法执行 {label}/{exe_name(name)}（{p}）：{err}\n{PRECONDITION_HINT}") from err
        if r.returncode != 0:
            raise ProjectUsageError(
                f"{label}/{exe_name(name)} --version 失败（rc={r.returncode}）：{r.stderr.strip()}\n{PRECONDITION_HINT}"
            )
        versions[name] = r.stdout.strip()
    return d, versions


def resolve_hosts_dir(explicit: str | None, bin_dir: Path, label: str) -> Path:
    """Locate `hosts/{agy,claude}` from explicit flag, release layout, or repo."""
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit).resolve())
    else:
        candidates.extend(
            [
                bin_dir.parent / "hosts",
                bin_dir.parent.parent / "src" / "aigit-plus" / "aigit-agent" / "hosts",
                REPO_HOSTS_DIR,
            ]
        )
    for cand in candidates:
        if all((cand / h / rel).is_file() for h, rels in HOST_MANIFESTS.items() for rel in rels):
            return cand.resolve()
    tried = ", ".join(str(c) for c in candidates)
    raise ProjectUsageError(
        f"{label} 缺少内置宿主包 hosts/{{agy,claude}}（已检查：{tried}）\n{PRECONDITION_HINT}"
    )


def stage_release_tree(
    root: Path, old_bin: Path, new_bin: Path, old_hosts: Path, new_hosts: Path
) -> Path:
    """Stage `install/{old,new}/{bin,hosts}` once per run (hardlink or copy)."""
    inst = root / "_release_install"
    if inst.exists():
        return inst
    for ver, bsrc, hsrc in (("old", old_bin, old_hosts), ("new", new_bin, new_hosts)):
        bdir = inst / ver / "bin"
        bdir.mkdir(parents=True)
        for name in REQUIRED_BINS:
            src, dst = bsrc / exe_name(name), bdir / exe_name(name)
            try:
                os.link(src, dst)
            except OSError:
                shutil.copy2(src, dst)
        for host in PROJECT_HOSTS:
            shutil.copytree(hsrc / host, inst / ver / "hosts" / host)
    return inst


FAKE_AGY_PY = (
    "import sys\n"
    "if len(sys.argv) >= 3 and sys.argv[1] == 'plugin' and sys.argv[2] == 'list':\n"
    "    sys.stdout.write('[]\\n')\n"
    "sys.exit(0)\n"
)

FAKE_CLAUDE_PY = r"""import json, os, sys
from pathlib import Path

args = sys.argv[1:]
sub1, sub2 = (args[0] if len(args) > 0 else ""), (args[1] if len(args) > 1 else "")
proj = Path(".claude/settings.json")
cfg_dir = Path(os.environ.get("CLAUDE_CONFIG_DIR") or (Path.home() / ".claude"))
user_cfg = cfg_dir / "settings.json"


def load_obj(path: Path) -> dict:
    try:
        val = json.loads(path.read_text(encoding="utf-8"))
        return val if isinstance(val, dict) else {}
    except Exception:
        return {}


def enabled_in(path: Path) -> bool:
    ep = load_obj(path).get("enabledPlugins")
    return isinstance(ep, dict) and (
        ep.get("aigit-agent@aigit") is True or ep.get("aigit-agent") is True
    )


def scope_of(argv: list[str]) -> str:
    for i, item in enumerate(argv):
        if item == "--scope" and i + 1 < len(argv):
            return argv[i + 1]
    return "user"


if sub1 == "plugin" and sub2 == "list":
    entries = []
    if enabled_in(proj):
        entries.append(
            {"id": "aigit-agent@aigit", "scope": "project", "enabled": True, "projectPath": os.getcwd()}
        )
    if enabled_in(user_cfg):
        entries.append({"id": "aigit-agent@aigit", "scope": "user", "enabled": True})
    sys.stdout.write(json.dumps(entries) + "\n")
    sys.exit(0)

if sub1 == "plugin" and sub2 == "install":
    scope = scope_of(args)
    target = proj if scope == "project" else user_cfg
    target.parent.mkdir(parents=True, exist_ok=True)
    data = load_obj(target) if target.is_file() else {}
    ep = data.get("enabledPlugins")
    ep = ep if isinstance(ep, dict) else {}
    ep["aigit-agent@aigit"] = True
    data["enabledPlugins"] = ep
    target.write_text(json.dumps(data, ensure_ascii=False) + "\n", encoding="utf-8")
    mp = cfg_dir / "plugins" / "known_marketplaces.json"
    mp.parent.mkdir(parents=True, exist_ok=True)
    package = args[args.index("--marketplace") + 1]
    mp.write_text(json.dumps({"aigit": {"source": {"source": "directory", "path": package}}}) + "\n", encoding="utf-8")
    sys.stdout.write(json.dumps({"command": "install", "outcome": "ok", "scope": scope}) + "\n")
    sys.exit(0)

if sub1 == "plugin" and sub2 == "uninstall":
    scope = scope_of(args)
    target = proj if scope == "project" else user_cfg
    if target.is_file():
        data = load_obj(target)
        ep = data.get("enabledPlugins")
        if isinstance(ep, dict):
            ep.pop("aigit-agent@aigit", None)
            ep.pop("aigit-agent", None)
            data["enabledPlugins"] = ep
        target.write_text(json.dumps(data, ensure_ascii=False) + "\n", encoding="utf-8")
    sys.stdout.write(json.dumps({"command": "uninstall", "outcome": "ok", "scope": scope}) + "\n")
    sys.exit(0)

sys.exit(1)
"""


def write_python_shim(sb: Path, name: str, py_code: str) -> None:
    """Create a minimal offline shim in isolated `sysbin` backed by stdlib Python."""
    py_file = sb / f"_shim_{name}.py"
    py_file.write_text(py_code, encoding="utf-8")
    py_exe = str(sb / "python3") if os.name == "posix" else sys.executable
    if os.name == "posix":
        shim = sb / name
        shim.write_text(f'#!/bin/sh\nexec "{py_exe}" "{py_file}" "$@"\n', encoding="utf-8")
        shim.chmod(shim.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    else:
        shim = sb / f"{name}.cmd"
        shim.write_text(f'@echo off\r\n"{py_exe}" "{py_file}" %*\r\n', encoding="utf-8")


def build_host_sysbin(root: Path, hosts: tuple[str, ...]) -> Path:
    sb = root / "sysbin"
    sb.mkdir(parents=True, exist_ok=True)
    if os.name == "posix":
        for tool in ("git", "env", "sh", "python3"):
            tgt = sys.executable if tool == "python3" else shutil.which(tool)
            if not tgt and tool in ("git", "sh"):
                raise ProjectUsageError(f"缺少系统工具：{tool}")
            if tgt and not (sb / tool).exists():
                os.symlink(tgt, sb / tool)
    if "agy" in hosts:
        write_python_shim(sb, "agy", FAKE_AGY_PY)
    if "claude" in hosts:
        write_python_shim(sb, "claude", FAKE_CLAUDE_PY)
    return sb


class ReleaseSandbox:
    """Isolated temp HOME + `install/{old,new}/{bin,hosts}` + `current` symlink."""

    def __init__(self, case_dir: Path, shared_install: Path, hosts: tuple[str, ...]) -> None:
        self.root = case_dir
        self.shared_install = shared_install
        self.home, self.tmp, self.install = case_dir / "home", case_dir / "tmp", case_dir / "install"
        for d in (self.home, self.tmp, self.install):
            d.mkdir(parents=True, exist_ok=True)
        (self.home / ".gitconfig").write_text("", encoding="utf-8")
        self.sysbin = build_host_sysbin(case_dir, hosts)
        self.current = self.install / "current"
        self.switch("new")

    def switch(self, ver: str) -> None:
        """Atomically switch `install/current` symlink between `old` and `new`."""
        check(ver in ("old", "new"), f"未知版本目标：{ver}")
        target = self.shared_install / ver
        tmp_link = self.install / f".current.tmp.{os.getpid()}"
        if tmp_link.exists() or tmp_link.is_symlink():
            tmp_link.unlink()
        try:
            os.symlink(target, tmp_link)
            os.replace(tmp_link, self.current)
        except OSError as err:
            raise ProjectUsageError(f"无法原子切换 current 软链：{err}\n{PRECONDITION_HINT}") from err

    def bin_dir(self) -> Path:
        return self.current / "bin"

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        e = {k: os.environ[k] for k in KEEP_ENV if k in os.environ}
        base = str(self.sysbin) if os.name == "posix" else f"{self.sysbin}{os.pathsep}{os.environ.get('PATH', '')}"
        e.update(
            PATH=f"{self.bin_dir()}{os.pathsep}{base}",
            HOME=str(self.home),
            TMPDIR=str(self.tmp),
            XDG_CONFIG_HOME=str(self.home / ".config"),
            XDG_DATA_HOME=str(self.home / ".local/share"),
            XDG_CACHE_HOME=str(self.home / ".cache"),
            XDG_STATE_HOME=str(self.home / ".local/state"),
            GIT_CONFIG_GLOBAL=str(self.home / ".gitconfig"),
            GIT_CONFIG_NOSYSTEM="1",
            CLAUDE_CONFIG_DIR=str(self.home / ".claude"),
            CODEX_HOME=str(self.home / ".codex"),
            DSH_HOME=str(self.home / ".dsh"),
            AIGIT_EXE=str(self.bin_dir() / exe_name("aigit")),
            **(extra or {}),
        )
        return e

    def run(
        self, cmd: list[str], cwd: Path, inp: str | None = None, expect_rc: int | None = 0
    ) -> subprocess.CompletedProcess[str]:
        r = subprocess.run(
            cmd,
            cwd=str(cwd),
            env=self.env(),
            input=inp,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=45,
        )
        if expect_rc is not None:
            check(
                r.returncode == expect_rc,
                f"rc={r.returncode}!={expect_rc}: {cmd}\nout={r.stdout[:260]}\nerr={r.stderr[:260]}",
            )
        return r

    def aigit(self, cwd: Path, args: list[str], expect_rc: int | None = 0) -> dict[str, Any]:
        r = self.run(
            [str(self.bin_dir() / exe_name("aigit")), "-C", str(cwd), *args, "--json"],
            cwd,
            expect_rc=expect_rc,
        )
        try:
            data = json.loads(r.stdout)
        except json.JSONDecodeError as err:
            raise ProjectDrillError(f"非 JSON（{args}）：{err}\nout={r.stdout[:260]}\nerr={r.stderr[:260]}") from err
        check(isinstance(data, dict), f"JSON 非对象：{args}")
        return data

    def git(self, cwd: Path, args: list[str], expect_rc: int | None = 0) -> str:
        return self.run(["git", *args], cwd, expect_rc=expect_rc).stdout

    def init_git_repo(self, name: str) -> Path:
        repo = self.root / name
        (repo / "src").mkdir(parents=True)
        for g in (
            ["init", "-q", "-b", "main"],
            ["config", "user.name", "drill"],
            ["config", "user.email", "drill@example.invalid"],
        ):
            self.git(repo, g)
        (repo / "src/a.txt").write_text("a0\n", encoding="utf-8")
        self.git(repo, ["add", "."])
        self.git(repo, ["commit", "-qm", "init"])
        return repo

    def connect(self, repo: Path, wt_name: str) -> Path:
        wt = self.root / wt_name
        self.run([str(self.bin_dir() / exe_name("aigit")), "-C", str(repo), "connect", str(wt)], repo)
        self.wait_setup_events(repo)
        return wt

    def wait_setup_events(self, repo: Path) -> None:
        """Deterministically drain queued `setup` on-event deliveries."""
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            r = self.aigit(repo, ["plugin", "run"], expect_rc=None)
            if r.get("running") is True:
                time.sleep(0.03)
                continue
            ls = self.aigit(repo, ["plugin", "ls"])
            setup_ev = [
                p for p in ls.get("plugins", []) if p.get("name") == "setup" and p.get("point") == "on-event"
            ]
            if not setup_ev or setup_ev[0].get("behind") == 0 or setup_ev[0].get("failed") is not None:
                return
            time.sleep(0.03)
        raise ProjectDrillError("等待 setup on-event 处理超时")

    def generated_list(self, repo: Path) -> list[str]:
        r = self.run(["git", "config", "--get-all", "aigit.generated"], repo, expect_rc=None)
        return [ln.strip() for ln in r.stdout.splitlines() if ln.strip()] if r.returncode == 0 else []

    def exclude_text(self, repo: Path) -> str:
        p = repo / ".git/info/exclude"
        return p.read_text(encoding="utf-8") if p.is_file() else ""

    def status_uall(self, cwd: Path) -> str:
        return self.git(cwd, ["status", "--porcelain", "-uall"])

    def worktree_roots(self, repo: Path) -> list[Path]:
        out = self.git(repo, ["worktree", "list", "--porcelain"])
        roots = [Path(ln[9:].strip()) for ln in out.splitlines() if ln.startswith("worktree ")]
        return [p for p in roots if p.is_dir()] or [repo]


def assess_rollback_readiness(sb: ReleaseSandbox, repo: Path) -> dict[str, Any]:
    """Read-only pre-rollback audit while STILL on `new` before switching to `old`."""
    chk = sb.aigit(repo, ["setup", "--only", "agent", "--check"], expect_rc=None)
    hosts_by_name = {h.get("name"): h for h in chk.get("hosts", []) if isinstance(h, dict)}
    project_hosts = [h for h in PROJECT_HOSTS if hosts_by_name.get(h, {}).get("scope") == "project"]
    unclaimed = [u for u in chk.get("unclaimed", []) if isinstance(u, dict)]
    agy_unclaimed: list[str] = []
    claude_unclaimed: list[str] = []
    untracked_host_tree: list[str] = []

    for wt in sb.worktree_roots(repo):
        for item in unclaimed:
            if os.path.realpath(item.get("dir", "")) != os.path.realpath(wt):
                continue
            rel = str(item.get("path", ""))
            tag = f"{wt.name}:{rel}"
            if rel == ".claude/settings.json" and tag not in claude_unclaimed:
                claude_unclaimed.append(tag)
            elif rel.startswith(".agents/plugins/aigit-agent/") and tag not in agy_unclaimed:
                agy_unclaimed.append(tag)
        untracked = sb.git(wt, ["ls-files", "--others", "--", ".agents", ".claude"])
        for rel in (ln.strip() for ln in untracked.splitlines() if ln.strip()):
            if rel == ".claude/settings.json" or rel.startswith(".agents/plugins/aigit-agent/"):
                continue
            tag = f"{wt.name}:{rel}"
            if tag not in untracked_host_tree:
                untracked_host_tree.append(tag)

    blockers: list[str] = []
    if project_hosts:
        blockers.append("direct_switch_unsafe_generated_gap")
    if chk.get("dir_hook_registered") is True:
        blockers.append("dir_hook_active")
    if agy_unclaimed:
        blockers.append("agy_unclaimed_files_at_risk")
    if claude_unclaimed:
        blockers.append("claude_settings_at_risk")
    if untracked_host_tree:
        blockers.append("untracked_host_tree_files_would_be_hidden")

    user_file_blockers = bool(agy_unclaimed or claude_unclaimed or untracked_host_tree)
    return {
        "can_direct_switch": not blockers,
        "can_reinstall_old_setup_after_new_remove": not user_file_blockers,
        "project_hosts": project_hosts,
        "blockers": blockers,
        "agy_unclaimed": agy_unclaimed,
        "claude_unclaimed": claude_unclaimed,
        "untracked_host_tree": untracked_host_tree,
        "new_check_ok": chk.get("ok"),
        "new_check_problems": chk.get("problems", []),
    }
