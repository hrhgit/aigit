#!/usr/bin/env python3
"""End-to-end smoke runner for `aigit-agent-demo` against prebuilt binaries.

Usage:
  python3 smoke.py --bin-dir /path/to/target/debug [--adapter PATH] [--keep-temp] [--json]

Creates an isolated temporary repository, worktree, HOME, and wake inbox, and
never touches the current repository, real user config, or real host binaries.
"""

import argparse
import json
import os
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

DEFAULT_ADAPTER = Path(__file__).resolve().parent / "aigit-agent-demo"
REQUIRED_BINS = ("aigit", "aigit-setup", "aigit-agent")
STRIP_ENV = (
    "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "AIGIT_EXE",
    "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN", "AIGIT_DEMO_DROP_ACK",
    "AIGIT_DEMO_WAKE_OUTCOME", "AIGIT_DEMO_HOST_ID", "CLAUDE_CONFIG_DIR",
    "CODEX_HOME", "DSH_HOME", "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR", "GIT_PREFIX",
)


class SmokeError(RuntimeError):
    pass


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise SmokeError(msg)


def build_isolated_env(bin_dir: Path, root: Path, home: Path) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in STRIP_ENV}
    if os.name == "posix":
        # Expose only essential system tools so real host CLIs on PATH are never probed.
        sysbin = root / "sysbin"
        sysbin.mkdir(exist_ok=True)
        for name in ("git", "env", "sh", "python3"):
            target = sys.executable if name == "python3" else shutil.which(name)
            if target and not (sysbin / name).exists():
                os.symlink(target, sysbin / name)
        path_val = f"{bin_dir}{os.pathsep}{sysbin}"
    else:
        path_val = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
    env.update(
        PATH=path_val,
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"),
        GIT_CONFIG_NOSYSTEM="1",
    )
    return env


def run(args: list[str], cwd: Path, env: dict, inp: str | None = None, ok: bool = True) -> subprocess.CompletedProcess:
    res = subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=45,
    )
    if ok and res.returncode != 0:
        raise SmokeError(
            f"命令失败（exit={res.returncode}）：{' '.join(args)}\n"
            f"stdout: {res.stdout.strip()}\nstderr: {res.stderr.strip()}"
        )
    return res


def run_json(args: list[str], cwd: Path, env: dict, inp: str | None = None) -> dict:
    res = run(args, cwd, env, inp=inp, ok=True)
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError as err:
        raise SmokeError(f"输出不是合法 JSON（{' '.join(args)}）：{err}\nstdout: {res.stdout}") from err
    if not isinstance(data, dict):
        raise SmokeError(f"JSON 顶层不是对象：{' '.join(args)}")
    return data


def held_keys(bin_dir: Path, wt: Path, env: dict) -> tuple[dict, set[str]]:
    status = run_json([str(bin_dir / "aigit"), "-C", str(wt), "agent", "status", "--json"], wt, env)
    check(status.get("ok") is True, f"agent status 失败：{status}")
    wt_real = os.path.realpath(wt)
    for entry in status.get("dirs", []):
        if os.path.realpath(entry.get("dir", "")) == wt_real:
            return entry, {item.get("key") for item in entry.get("held", []) if isinstance(item, dict)}
    return {}, set()


def call_hook(adapter: Path, hook_name: str, payload: dict, wt: Path, env: dict, expect_ok: bool = True):
    return run([str(adapter), "hook", hook_name], wt, env, inp=json.dumps(payload), ok=expect_ok)


def step_init_and_setup(bin_dir: Path, adapter: Path, root: Path, repo: Path, home: Path, env: dict) -> Path:
    (repo / "src").mkdir(parents=True)
    for gargs in (
        ["git", "init", "-q", "-b", "main"],
        ["git", "config", "user.name", "demo-smoke"],
        ["git", "config", "user.email", "demo-smoke@example.invalid"],
    ):
        run(gargs, repo, env)
    (repo / "src" / "a.txt").write_text("line 1\nline 2\n", encoding="utf-8")
    (repo / "src" / "b.txt").write_text("beta 1\nbeta 2\n", encoding="utf-8")
    run(["git", "add", "."], repo, env)
    run(["git", "commit", "-qm", "init"], repo, env)
    run(["git", "config", "--local", "aigit-agent.host.demo.path", str(adapter)], repo, env)

    aigit = str(bin_dir / "aigit")
    # 1. Dry-run (read-only)
    dry = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--dry-run", "--json"], repo, env)
    check(dry.get("ok") is True, f"setup --dry-run 未成功：{dry}")
    check(not (repo / ".demo-host" / "aigit-agent.json").exists(), "setup --dry-run 不应写入 .demo-host/aigit-agent.json")
    check(not (home / ".demo-host").exists(), "setup --dry-run 不应写入隔离 HOME")

    # 2. First install
    ins1 = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--json"], repo, env)
    check(ins1.get("ok") is True, f"首次 setup 失败：{ins1}")
    cfg_path = repo / ".demo-host" / "aigit-agent.json"
    check(cfg_path.is_file(), "首次 setup 后缺少 .demo-host/aigit-agent.json（当前二进制可能尚未集成 host setup）")
    cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
    check(cfg.get("program") == str(adapter), f"原生配置 program 未指向绝对路径：{cfg}")
    git_st = run(["git", "status", "--porcelain"], repo, env).stdout
    check(".demo-host/aigit-agent.json" not in git_st, f"独占配置不应出现在 git status：{git_st}")

    # 3. Second install (idempotent)
    mtime = cfg_path.stat().st_mtime_ns
    ins2 = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--json"], repo, env)
    check(ins2.get("ok") is True and ins2.get("changed") is False, f"二次 setup 应幂等无改动：{ins2}")
    check(cfg_path.stat().st_mtime_ns == mtime, "二次 setup 不应重写未变化的 .demo-host/aigit-agent.json")

    # 4. Check
    chk = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--check", "--json"], repo, env)
    check(chk.get("ok") is True, f"setup --check 失败：{chk}")

    # 5. Connect workdir wt1 and ensure demo hook is installed there too
    wt1 = root / "wt1"
    run([aigit, "-C", str(repo), "connect", str(wt1)], repo, env)
    # connect returns before the asynchronous dir_connected subscription.
    # Observe its result without running a second installer that could mask a failure.
    deadline = time.monotonic() + 10
    while not (wt1 / ".demo-host" / "aigit-agent.json").is_file():
        check(time.monotonic() < deadline, "dir_connected 未给 wt1 安装 .demo-host/aigit-agent.json")
        time.sleep(0.03)
    chk2 = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--check", "--json"], repo, env)
    check(chk2.get("ok") is True, f"接入 wt1 后 setup --check 失败：{chk2}")
    return wt1


def current_holds(bin_dir: Path, wt: Path, env: dict) -> list[dict]:
    data = run_json([str(bin_dir / "aigit"), "-C", str(wt), "hold", "--json"], wt, env)
    check(data.get("ok") is True, f"aigit hold --json 失败：{data}")
    holds = data.get("holds", [])
    check(isinstance(holds, list), f"aigit hold --json 返回异常 holds：{data}")
    return holds


def make_short_circuit_env(root: Path, env: dict) -> tuple[dict, Path | None]:
    if os.name != "posix":
        missing = str(root / "must-not-run")
        return dict(env, AIGIT_AGENT_BIN=missing, AIGIT_EXE=missing), None
    trap_dir, trap_log = root / "trap-bins", root / "trap-launches.log"
    trap_dir.mkdir(exist_ok=True)
    if trap_log.exists():
        trap_log.unlink()
    for name in ("aigit-agent", "aigit", "git"):
        p = trap_dir / name
        p.write_text(
            "#!/bin/sh\n"
            f'printf "%s\\n" {shlex.quote(name)} >> "$SMOKE_TRAP_LOG"\n'
            f'printf "smoke trap: unexpected %s\\n" {shlex.quote(name)} >&2\n'
            "exit 97\n",
            encoding="utf-8",
        )
        p.chmod(p.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    sysbin_nogit = root / "sysbin-nogit"
    sysbin_nogit.mkdir(exist_ok=True)
    for name in ("env", "sh", "python3"):
        target = sys.executable if name == "python3" else shutil.which(name)
        if target and not (sysbin_nogit / name).exists():
            os.symlink(target, sysbin_nogit / name)
    senv = dict(
        env,
        PATH=f"{trap_dir}{os.pathsep}{sysbin_nogit}",
        AIGIT_AGENT_BIN=str(trap_dir / "aigit-agent"),
        AIGIT_EXE=str(trap_dir / "aigit"),
        SMOKE_TRAP_LOG=str(trap_log),
    )
    return senv, trap_log


def make_counting_agent_env(bin_dir: Path, root: Path, env: dict) -> tuple[dict, Path | None]:
    if os.name != "posix":
        return env, None
    shim_dir, count_log = root / "count-bins", root / "agent-count.log"
    shim_dir.mkdir(exist_ok=True)
    if count_log.exists():
        count_log.unlink()
    shim = shim_dir / "aigit-agent"
    real = str(bin_dir / "aigit-agent")
    shim.write_text(
        "#!/bin/sh\n"
        'printf "1\\n" >> "$SMOKE_COUNT_LOG"\n'
        f'exec {shlex.quote(real)} "$@"\n',
        encoding="utf-8",
    )
    shim.chmod(shim.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return dict(env, AIGIT_AGENT_BIN=str(shim), SMOKE_COUNT_LOG=str(count_log)), count_log


def step_before_tool_fastpath_and_delivery(
    bin_dir: Path, adapter: Path, root: Path, wt1: Path, session: str, env: dict
) -> None:
    # A. Ordinary BeforeTool (`edit`, `read`, `search`) must launch 0 base/aigit/git processes.
    short_env, trap_log = make_short_circuit_env(root, env)
    for tool_name, tool_input in (
        ("edit", {"path": "src/a.txt"}),
        ("read", {"path": "src/a.txt"}),
        ("search", {"path": "src", "background": False}),
    ):
        r_pre = call_hook(adapter, "before_tool", {
            "hook": "before_tool", "session": session, "cwd": str(wt1),
            "tool_name": tool_name, "tool_input": tool_input,
        }, wt1, short_env)
        check(r_pre.stdout == "" and r_pre.stderr == "", f"普通 BeforeTool({tool_name}) 快速短路应无输出：{r_pre.stdout!r} {r_pre.stderr!r}")
    if trap_log and trap_log.exists():
        trapped = [ln for ln in trap_log.read_text(encoding="utf-8").splitlines() if ln.strip()]
        check(not trapped, f"普通 BeforeTool 不应启动额外 aigit-agent/aigit/git 进程：{trapped}")

    # B. Background, anomalous (`run_in_background: 0`, conflicting names), and whole-file `write` MUST reach base.
    cenv, count_log = make_counting_agent_env(bin_dir, root, env)
    def run_counted(label: str, payload: dict) -> subprocess.CompletedProcess:
        if count_log and count_log.exists():
            count_log.unlink()
        res = call_hook(adapter, "before_tool", payload, wt1, cenv)
        if count_log is not None:
            n = len([ln for ln in count_log.read_text(encoding="utf-8").splitlines() if ln.strip()]) if count_log.exists() else 0
            check(n == 1, f"{label} 应送达 aigit-agent 一次，实际启动 {n} 次")
        return res

    for label, cid, payload in (
        ("后台 edit", "demo-bg1", {"hook": "before_tool", "session": session, "cwd": str(wt1), "call_id": "demo-bg1", "tool_name": "edit", "tool_input": {"path": "src/a.txt", "run_in_background": True}}),
        ("异常 run_in_background=0", "demo-anom1", {"hook": "before_tool", "session": session, "cwd": str(wt1), "call_id": "demo-anom1", "tool_name": "edit", "tool_input": {"path": "src/a.txt", "run_in_background": 0}}),
        ("冲突 tool_name/name", "demo-conf1", {"hook": "before_tool", "session": session, "cwd": str(wt1), "call_id": "demo-conf1", "tool_name": "edit", "name": "write", "tool_input": {"path": "src/a.txt"}}),
    ):
        run_counted(label, payload)
        check(bool(current_holds(bin_dir, wt1, env)), f"{label} 应实际建立目录占位")
        call_hook(adapter, "after_tool", {
            "hook": "after_tool", "session": session, "cwd": str(wt1),
            "call_id": cid, "tool_name": "edit", "tool_input": {"path": "src/a.txt"}, "ok": True,
        }, wt1, env)
        check(not current_holds(bin_dir, wt1, env), f"{label} 结束后应释放占位")

    r_wf = run_counted("整文件 write", {
        "hook": "before_tool", "session": session, "cwd": str(wt1),
        "tool_name": "write", "tool_input": {"path": "src/new-smoke.txt"},
    })
    check(r_wf.stdout == "", f"新建文件整文件 write 不应误拦：{r_wf.stdout!r}")
    check(not current_holds(bin_dir, wt1, env), "常规整文件 write 不应附带多余占位")


def step_hooks_ack_and_wake(bin_dir: Path, adapter: Path, root: Path, wt1: Path, inbox_file: Path, env: dict) -> None:
    aigit = str(bin_dir / "aigit")
    session = "demo-s1"

    # 1. SessionStart
    call_hook(adapter, "session_start", {
        "hook": "session_start", "session": session, "cwd": str(wt1),
        "source": "startup", "wake_inbox": str(inbox_file),
    }, wt1, env)
    dir_info, _ = held_keys(bin_dir, wt1, env)
    check(dir_info.get("session") == session, f"session_start 后未记录会话 {session}：{dir_info}")

    # 2. Ordinary BeforeTool 0-proc short-circuit + background/anomalous/whole-file delivery
    step_before_tool_fastpath_and_delivery(bin_dir, adapter, root, wt1, session, env)

    # 3. Simulated file edit + AfterTool (write recorded in status)
    (wt1 / "src" / "a.txt").write_text("line 1\nline 2 edited by demo\n", encoding="utf-8")
    call_hook(adapter, "after_tool", {
        "hook": "after_tool", "session": session, "cwd": str(wt1),
        "tool_name": "edit", "tool_input": {"path": "src/a.txt"}, "ok": True,
    }, wt1, env)
    dir_after_edit, _ = held_keys(bin_dir, wt1, env)
    check("src/a.txt" in (dir_after_edit.get("wrote") or []), f"after_tool 写操作未记录 src/a.txt：{dir_after_edit}")

    # 4. Cannot-deliver moment retains note, later deliverable moment carries it
    run_json([aigit, "-C", str(wt1), "agent", "tell", "--key", "demo-note-b", "--path", "src/b.txt", "--text", "同伴改了 b.txt"], wt1, env)
    (wt1 / "src" / "b.txt").write_text("beta 1\nbeta 2 edited\n", encoding="utf-8")
    r_nodeliv = call_hook(adapter, "after_tool", {
        "hook": "after_tool", "session": session, "cwd": str(wt1),
        "tool_name": "edit", "tool_input": {"path": "src/b.txt"}, "ok": True, "can_reply": False,
    }, wt1, env)
    check(r_nodeliv.stdout == "", f"can_reply=false 不应输出回复：{r_nodeliv.stdout!r}")
    _, keys = held_keys(bin_dir, wt1, env)
    check("demo-note-b" in keys, f"不能交时应保留待交消息 demo-note-b：{keys}")

    r_bm = call_hook(adapter, "before_model", {
        "hook": "before_model", "session": session, "cwd": str(wt1),
    }, wt1, env)
    bm_reply = json.loads(r_bm.stdout) if r_bm.stdout.strip() else {}
    check(bm_reply.get("action") == "context" and "同伴改了 b.txt" in bm_reply.get("text", ""),
          f"before_model 应带出滞留消息：{r_bm.stdout!r}")

    # 5. ack=true + injected drop_ack keeps todo, then normal ack confirms delivery
    run_json([aigit, "-C", str(wt1), "agent", "tell", "--key", "demo-todo-ack", "--todo", "--text", "修好 ack 待办"], wt1, env)
    r_drop = call_hook(adapter, "turn_end", {
        "hook": "turn_end", "session": session, "cwd": str(wt1),
        "outcome": "normal", "background": False, "can_continue": True, "fault": "drop_ack",
    }, wt1, env, expect_ok=False)
    check(r_drop.returncode != 0, "注入 drop_ack 时适配器必须非零退出")
    _, keys_after_drop = held_keys(bin_dir, wt1, env)
    check("demo-todo-ack" in keys_after_drop, f"丢回执后绝不能丢待办 demo-todo-ack：{keys_after_drop}")

    r_ack = call_hook(adapter, "turn_end", {
        "hook": "turn_end", "session": session, "cwd": str(wt1),
        "outcome": "normal", "background": False, "can_continue": True,
    }, wt1, env)
    ack_reply = json.loads(r_ack.stdout) if r_ack.stdout.strip() else {}
    check(ack_reply.get("action") == "continue" and "修好 ack 待办" in ack_reply.get("reason", ""),
          f"带 ack 的 TurnEnd 应返回 continue：{r_ack.stdout!r}")
    _, keys_after_ack = held_keys(bin_dir, wt1, env)
    check("demo-todo-ack" not in keys_after_ack, f"回执确认后 demo-todo-ack 应已结清：{keys_after_ack}")

    # 6. Clean TurnEnd -> idle -> reverse wake into temporary inbox
    r_idle = call_hook(adapter, "turn_end", {
        "hook": "turn_end", "session": session, "cwd": str(wt1),
        "outcome": "normal", "background": False, "can_continue": True,
    }, wt1, env)
    check(r_idle.stdout == "", f"无待办的干净 TurnEnd 不应输出回复：{r_idle.stdout!r}")
    dir_idle, _ = held_keys(bin_dir, wt1, env)
    check(dir_idle.get("idle") is not None, f"干净 TurnEnd 后应进入空闲态：{dir_idle}")

    run_json([aigit, "-C", str(wt1), "agent", "tell", "--key", "demo-todo-wake", "--todo", "--text", "唤醒 demo 处理新待办"], wt1, env)
    check(inbox_file.is_file(), f"反向 wake 未写入临时收件箱：{inbox_file}")
    inbox_rows = [json.loads(ln) for ln in inbox_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
    check(
        any(row.get("id") == "demo" and row.get("session") == session and "唤醒 demo 处理新待办" in row.get("text", "") and "token" not in row for row in inbox_rows),
        f"临时收件箱未收到预期的 wake 记录：{inbox_rows}",
    )


def git_dir_of(wt: Path, env: dict) -> Path:
    out = run(["git", "--no-optional-locks", "rev-parse", "--git-dir"], wt, env).stdout.strip()
    p = Path(out)
    return p if p.is_absolute() else (wt / p).resolve()


def verify_same_path_recreated_protection(aigit: str, repo: Path, wt1: Path, cfg_bytes: bytes, env: dict) -> None:
    run(["git", "worktree", "remove", "--force", str(wt1)], repo, env)
    run(["git", "worktree", "add", "-q", "-b", "wt1-reborn", str(wt1)], repo, env)
    wt1_gd = git_dir_of(wt1, env)
    check(not (wt1_gd / "aigit-agent-demo-owned.json").exists(), "新建同路径工作树 git dir 不应带旧归属证据")
    (wt1 / ".demo-host").mkdir(exist_ok=True)
    cfg = wt1 / ".demo-host" / "aigit-agent.json"
    cfg.write_bytes(cfg_bytes)

    for extra in (["--check"], ["--dry-run"]):
        r = run([aigit, "-C", str(wt1), "setup", "--host", "demo", "--project", *extra, "--json"], wt1, env, ok=False)
        check(r.returncode != 0, f"同路径重建预置同内容配置在 {extra} 下必须报错拒绝：{r.stdout}")
        check(not (wt1_gd / "aigit-agent-demo-owned.json").exists(), f"{extra} 不得写入归属证据")
        check(cfg.read_bytes() == cfg_bytes, f"{extra} 不得改动预置配置")

    rm = run_json([aigit, "-C", str(wt1), "setup", "--host", "demo", "--project", "--remove", "--json"], wt1, env)
    check(rm.get("ok") is True, f"含无证据预置文件时单家移除不应阻塞：{rm}")
    check(cfg.is_file() and cfg.read_bytes() == cfg_bytes, "移除不得误删同路径重建工作树里的预置同内容配置")

    cfg.unlink()
    reins = run_json([aigit, "-C", str(wt1), "setup", "--host", "demo", "--project", "--json"], wt1, env)
    check(reins.get("ok") is True and (wt1_gd / "aigit-agent-demo-owned.json").is_file(), f"清理后重装应成功写回证据：{reins}")
    rerm = run_json([aigit, "-C", str(wt1), "setup", "--host", "demo", "--project", "--remove", "--json"], wt1, env)
    check(rerm.get("ok") is True and not cfg.exists() and not (wt1_gd / "aigit-agent-demo-owned.json").exists(), f"重装后移除应清理配置与证据：{rerm}")


def step_remove_single_host(bin_dir: Path, adapter: Path, repo: Path, wt1: Path, home: Path, env: dict) -> None:
    aigit = str(bin_dir / "aigit")
    wt1_cfg = wt1 / ".demo-host" / "aigit-agent.json"
    cfg_bytes = wt1_cfg.read_bytes()
    wt1_gd = git_dir_of(wt1, env)
    check((wt1_gd / "aigit-agent-demo-owned.json").is_file(), "安装后 wt1 git dir 缺少独立归属证据")
    check(not (wt1_gd / "aigit-generated.json").exists(), "demo 适配器不应写入 aigit-generated.json 交给 disk")

    # Plant bystander user files that must survive removal.
    user_note = wt1 / ".demo-host" / "user-note.txt"
    user_note.write_text("keep-user-file\n", encoding="utf-8")
    (wt1 / ".claude").mkdir(exist_ok=True)
    other_host = wt1 / ".claude" / "user-keep.json"
    other_host.write_text('{"keep":true}\n', encoding="utf-8")

    single = [aigit, "-C", str(repo), "setup", "--host", "demo", "--project", "--remove", "--json"]
    rplan = run_json([*single, "--dry-run"], repo, env)
    check(rplan.get("ok") is True, f"单家移除预演失败：{rplan}")
    check((repo / ".demo-host" / "aigit-agent.json").is_file(), "预演不得提前删除文件")
    rem = run_json(single, repo, env)
    check(rem.get("ok") is True, f"单家移除失败：{rem}")
    check(not (repo / ".demo-host" / "aigit-agent.json").exists(), "repo/.demo-host/aigit-agent.json 应已移除")
    check(not wt1_cfg.exists(), "wt1/.demo-host/aigit-agent.json 应已移除")
    check(not (wt1_gd / "aigit-agent-demo-owned.json").exists(), "移除后应清理 wt1 归属证据")
    check(user_note.read_text(encoding="utf-8") == "keep-user-file\n", "单家移除不应删除同目录用户文件")
    check(other_host.read_text(encoding="utf-8") == '{"keep":true}\n', "单家移除不应影响其他宿主文件")

    # Recreated same-path worktree with pre-planted byte-identical config must not be claimed or deleted.
    verify_same_path_recreated_protection(aigit, repo, wt1, cfg_bytes, env)

    # Repo-level agent registration and user host path registration remain intact.
    st = run_json([aigit, "-C", str(repo), "agent", "status", "--json"], repo, env)
    check(st.get("installed") is True, f"移除单家宿主不应撤掉仓库级 agent 插件登记：{st}")
    reg = run(["git", "config", "--local", "--get", "aigit-agent.host.demo.path"], repo, env).stdout.strip()
    check(reg == str(adapter), f"移除单家宿主不应改用户的 host.demo.path 登记：{reg}")

    # Full setup --remove also succeeds cleanly without touching user registration or isolated HOME.
    full_rm = run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--project", "--remove", "--json"], repo, env)
    check(full_rm.get("ok") is True, f"setup --remove 失败：{full_rm}")
    reg2 = run(["git", "config", "--local", "--get", "aigit-agent.host.demo.path"], repo, env).stdout.strip()
    check(reg2 == str(adapter), f"setup --remove 不应改用户的 host.demo.path 登记：{reg2}")
    check(not (home / ".demo-host").exists(), "全流程不应向隔离 HOME 写入 demo 配置")


def main() -> int:
    ap = argparse.ArgumentParser(description="Run end-to-end demo-host smoke against prebuilt binaries.")
    ap.add_argument("--bin-dir", required=True, help="Directory with prebuilt aigit, aigit-setup, aigit-agent")
    ap.add_argument("--adapter", default=str(DEFAULT_ADAPTER), help="Path to aigit-agent-demo executable")
    ap.add_argument("--keep-temp", action="store_true", help="Keep temporary workspace on exit")
    ap.add_argument("--json", dest="as_json", action="store_true", help="Print JSON summary")
    opts = ap.parse_args()

    bin_dir = Path(opts.bin_dir).resolve()
    adapter = Path(opts.adapter).resolve()
    for name in REQUIRED_BINS:
        p = bin_dir / name
        if not (p.is_file() and os.access(p, os.X_OK)):
            sys.stderr.write(f"smoke: 缺少可执行文件 {p}\n")
            return 2
    if not (adapter.is_file() and os.access(adapter, os.X_OK)):
        sys.stderr.write(f"smoke: 适配器不可执行或不存在：{adapter}\n")
        return 2

    root = Path(tempfile.mkdtemp(prefix="aigit-demo-smoke-")).resolve()
    home, repo, inbox_dir = root / "home", root / "repo", root / "inbox"
    home.mkdir()
    inbox_dir.mkdir()
    env = build_isolated_env(bin_dir, root, home)
    steps: list[str] = []
    try:
        wt1 = step_init_and_setup(bin_dir, adapter, root, repo, home, env)
        steps.append("setup_dry_run_install_twice_check_connect")
        step_hooks_ack_and_wake(bin_dir, adapter, root, wt1, inbox_dir / "demo.jsonl", env)
        steps.append("hooks_short_circuit_edit_nodeliver_ack_drop_ack_wake")
        step_remove_single_host(bin_dir, adapter, repo, wt1, home, env)
        steps.append("remove_single_host_and_setup_remove")
    except SmokeError as err:
        report = {"ok": False, "bin_dir": str(bin_dir), "adapter": str(adapter), "steps": steps, "error": str(err)}
        if opts.as_json:
            print(json.dumps(report, ensure_ascii=False))
        else:
            sys.stderr.write(f"smoke FAILED: {err}\n")
        return 1
    finally:
        if opts.keep_temp:
            sys.stderr.write(f"smoke kept temp dir: {root}\n")
        else:
            shutil.rmtree(root, ignore_errors=True)

    report = {"ok": True, "bin_dir": str(bin_dir), "adapter": str(adapter), "steps": steps}
    if opts.as_json:
        print(json.dumps(report, ensure_ascii=False))
    else:
        print(f"smoke OK ({len(steps)} stages passed): {', '.join(steps)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
