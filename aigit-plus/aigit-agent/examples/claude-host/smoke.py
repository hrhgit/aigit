#!/usr/bin/env python3
"""End-to-end offline smoke test for the standalone `claude-code` adapter bundle.

Copies `aigit-agent-claude-code` + `claude_host/` into isolated temporary install
directories and verifies against prebuilt `aigit`, `aigit-agent`, and `aigit-setup`:
  1. Zero-write read-only setup on missing and partial `.claude/settings.json`
  2. Manually configured 9 hooks coexisting with user config and built-in `claude`
  3. All 9 forward hooks, native replies (`nothing`/`context`/`deny`/`continue`), ack
  4. In-place upgrade (`file_stamp`) and new-path drift detection
  5. Honest `--remove` refusal while hooks exist -> manual removal -> clean uninstall

Usage:
  python3 smoke.py --bin-dir /path/to/target/debug [--json] [--keep-temp]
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

BUNDLE_DIR = Path(__file__).resolve().parent
REQUIRED_BINS = ("aigit", "aigit-agent", "aigit-setup")
NINE_HOOKS = (
    "SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse",
    "PostToolUse", "PostToolUseFailure", "Stop", "StopFailure", "SubagentStop",
)
STRIP_ENV = (
    "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "AIGIT_EXE",
    "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN", "AIGIT_CLAUDE_HOST_TIMEOUT",
    "CLAUDE_CONFIG_DIR", "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN", "CODEX_HOME", "DSH_HOME",
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX",
)


class SmokeError(RuntimeError):
    pass


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise SmokeError(msg)


def copy_runtime_bundle(src_dir: Path, dest_dir: Path) -> Path:
    dest_dir.mkdir(parents=True, exist_ok=True)
    dst_exe = dest_dir / "aigit-agent-claude-code"
    shutil.copy2(src_dir / "aigit-agent-claude-code", dst_exe)
    dst_exe.chmod(dst_exe.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    shutil.copytree(
        src_dir / "claude_host", dest_dir / "claude_host",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    return dst_exe


def write_manual_settings(workdir: Path, program: str | None, hooks: tuple[str, ...] = NINE_HOOKS) -> None:
    cfg_dir = workdir / ".claude"
    cfg_dir.mkdir(exist_ok=True)
    hook_map: dict[str, list[dict]] = {
        "SessionStart": [{"hooks": [{"type": "command", "command": "aigit-agent hook claude SessionStart"}]}],
    }
    if program is not None:
        cmd_prog = shlex.quote(program) if " " in program else program
        for ev in hooks:
            hook_map.setdefault(ev, []).append(
                {"hooks": [{"type": "command", "command": f"{cmd_prog} hook {ev}"}]}
            )
    cfg = {"user": True, "hooks": hook_map}
    (cfg_dir / "settings.json").write_text(json.dumps(cfg, indent=2) + "\n", encoding="utf-8")


def build_env(bin_dir: Path, root: Path, home: Path) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in STRIP_ENV}
    if os.name == "posix":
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
        PATH=path_val, HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"), GIT_CONFIG_NOSYSTEM="1",
    )
    return env


def run(args: list[str], cwd: Path, env: dict, inp: str | None = None, ok: bool = True):
    res = subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=45,
    )
    if ok and res.returncode != 0:
        raise SmokeError(f"命令失败（exit={res.returncode}）：{' '.join(args)}\nstdout: {res.stdout.strip()}\nstderr: {res.stderr.strip()}")
    return res


def run_json(args: list[str], cwd: Path, env: dict, inp: str | None = None, ok: bool = True) -> dict:
    res = run(args, cwd, env, inp=inp, ok=ok)
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError as err:
        raise SmokeError(f"非 JSON 输出（{' '.join(args)}）：{err}\nstdout={res.stdout!r}") from err
    check(isinstance(data, dict), f"JSON 顶层非对象：{args}")
    return data


def held_info(bin_dir: Path, wt: Path, env: dict) -> tuple[dict, set[str]]:
    st = run_json([str(bin_dir / "aigit"), "-C", str(wt), "agent", "status", "--json"], wt, env)
    check(st.get("ok") is True, f"agent status 失败：{st}")
    wt_real = os.path.realpath(wt)
    for entry in st.get("dirs", []):
        if os.path.realpath(entry.get("dir", "")) == wt_real:
            return entry, {n.get("key") for n in entry.get("held", []) if isinstance(n, dict)}
    return {}, set()


def call_hook(adapter: Path, hook: str, payload: dict, wt: Path, env: dict, expect_ok: bool = True):
    return run([str(adapter), "hook", hook], wt, env, inp=json.dumps(payload), ok=expect_ok)


def step_init_and_verify_setup_states(bin_dir: Path, adapter_v1: Path, root: Path, repo: Path, home: Path, env: dict):
    (repo / "src").mkdir(parents=True)
    for args in (
        ["git", "init", "-q", "-b", "main"],
        ["git", "config", "user.name", "claude-smoke"],
        ["git", "config", "user.email", "claude-smoke@example.invalid"],
    ):
        run(args, repo, env)
    (repo / "src" / "a.txt").write_text("alpha 1\nalpha 2\n", encoding="utf-8")
    (repo / "src" / "b.txt").write_text("beta 1\nbeta 2\n", encoding="utf-8")
    run(["git", "add", "."], repo, env)
    run(["git", "commit", "-qm", "init"], repo, env)

    # Pre-existing user config + built-in claude hook in repo.
    write_manual_settings(repo, program=None)
    repo_before = (repo / ".claude" / "settings.json").read_text(encoding="utf-8")

    builtin = run_json([str(bin_dir / "aigit-agent"), "hosts", "--json"], repo, env)
    check(builtin.get("hosts") == ["claude", "codex", "agy", "dsh"], f"内置名单异常：{builtin}")

    aigit = str(bin_dir / "aigit")
    check(run_json([aigit, "-C", str(repo), "setup", "--only", "agent", "--json"], repo, env).get("ok") is True, "初始化 agent 失败")
    wt1, wt2 = root / "wt1", root / "wt2"
    run([aigit, "-C", str(repo), "connect", str(wt1)], repo, env)
    run([aigit, "-C", str(repo), "connect", str(wt2)], repo, env)
    run(["git", "config", "--local", "aigit-agent.host.claude-code.path", str(adapter_v1)], repo, env)

    # 1. Missing state: plan/check report installed=false; install MUST fail; remove succeeds; zero writes.
    p_miss = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--dry-run", "--json"], repo, env)
    check(p_miss.get("ok") is True and p_miss.get("changed") is False, f"缺失态 plan 异常：{p_miss}")
    c_miss = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--check", "--json"], repo, env, ok=False)
    check(c_miss.get("ok") is False and (c_miss.get("hosts") or [{}])[0].get("installed") is False, f"缺失态 check 不应报已接入：{c_miss}")
    i_miss = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--json"], repo, env, ok=False)
    check(i_miss.get("ok") is False, f"缺失态 install 不应谎报成功：{i_miss}")
    r_miss = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--remove", "--json"], repo, env)
    check(r_miss.get("ok") is True and r_miss.get("changed") is False, f"缺失态 remove 应成功：{r_miss}")
    check((repo / ".claude" / "settings.json").read_text(encoding="utf-8") == repo_before, "缺失态 setup 不得改动 .claude/settings.json")
    check(not (wt1 / ".claude").exists() and not (home / ".claude").exists(), "缺失态 setup 不得写任何文件")

    # 2. Partial state (3/9 hooks in wt1): install and remove BOTH must refuse honestly.
    write_manual_settings(wt1, str(adapter_v1), hooks=("SessionStart", "Stop", "SessionEnd"))
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--json"], repo, env, ok=False).get("ok") is False, "残缺配置 install 不应成功")
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--remove", "--json"], repo, env, ok=False).get("ok") is False, "残缺配置 remove 不应谎报已卸载")

    # 3. Complete manually placed 9 hooks (coexisting with built-in claude & user settings) across all 3 dirs.
    for d in (repo, wt1, wt2):
        write_manual_settings(d, str(adapter_v1))
    s_plan = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--dry-run", "--json"], repo, env)
    s_ins = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--json"], repo, env)
    s_chk = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--check", "--json"], repo, env)
    check(s_plan.get("ok") is True and s_ins.get("ok") is True and s_ins.get("changed") is False, f"已接态 setup 异常：{s_ins}")
    h0 = (s_chk.get("hosts") or [{}])[0]
    check(s_chk.get("ok") is True and h0.get("external") is True and h0.get("supports_project") is True and h0.get("installed") is True, f"已接态 check 异常：{s_chk}")
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--global", "--dry-run", "--json"], repo, env, ok=False).get("ok") is False, "global 范围应被拒绝")
    return wt1, wt2


def step_hooks_and_builtin_coexistence(bin_dir: Path, adapter: Path, root: Path, repo: Path, wt1: Path, wt2: Path, env: dict) -> None:
    aigit = str(bin_dir / "aigit")
    sid = "cc-s1"

    # Built-in `claude` runs concurrently in wt2 while external `claude-code` runs in wt1.
    run(
        [str(bin_dir / "aigit-agent"), "hook", "claude", "SessionStart"], wt2, env,
        inp=json.dumps({"hook_event_name": "SessionStart", "session_id": "builtin-wt2", "cwd": str(wt2)}),
    )

    call_hook(adapter, "SessionStart", {"hook_event_name": "SessionStart", "session_id": sid, "cwd": str(wt1), "source": "startup"}, wt1, env)
    call_hook(adapter, "UserPromptSubmit", {"hook_event_name": "UserPromptSubmit", "session_id": sid, "cwd": str(wt1)}, wt1, env)
    check(held_info(bin_dir, wt1, env)[0].get("session") == sid, "SessionStart 未登记 claude-code 会话")

    if os.name == "posix":
        trap = root / "trap-agent"
        trap.write_text("#!/bin/sh\nexit 97\n", encoding="utf-8")
        trap.chmod(trap.stat().st_mode | stat.S_IXUSR)
        r_fast = call_hook(
            adapter, "PreToolUse",
            {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Read", "tool_input": {"file_path": "src/a.txt"}},
            wt1, dict(env, AIGIT_AGENT_BIN=str(trap)),
        )
        check(r_fast.stdout == "", f"普通 PreToolUse 应短路：{r_fast.stdout!r}")

    call_hook(adapter, "PreToolUse", {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Bash", "tool_use_id": "tu-b", "tool_input": {"command": "pytest"}}, wt1, env)
    check(bool(run_json([aigit, "-C", str(wt1), "hold", "--json"], wt1, env).get("holds")), "Bash PreToolUse 应占位")
    call_hook(adapter, "PostToolUse", {"hook_event_name": "PostToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Bash", "tool_use_id": "tu-b", "tool_input": {"command": "pytest"}, "tool_response": {"stdout": "ok", "interrupted": False}}, wt1, env)
    check(not run_json([aigit, "-C", str(wt1), "hold", "--json"], wt1, env).get("holds"), "Bash PostToolUse 后应释放占位")
    call_hook(adapter, "PostToolUseFailure", {"hook_event_name": "PostToolUseFailure", "session_id": sid, "cwd": str(wt1), "tool_name": "Bash", "tool_input": {"command": "false"}, "error": "exit 1"}, wt1, env)

    # Context + ack
    run_json([aigit, "-C", str(wt1), "agent", "tell", "--key", "cc-note-a", "--path", "src/a.txt", "--text", "同伴改了 a.txt"], wt1, env)
    (wt1 / "src" / "a.txt").write_text("alpha 1\nalpha 2 edited\n", encoding="utf-8")
    r_ctx = call_hook(adapter, "PostToolUse", {"hook_event_name": "PostToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Edit", "tool_input": {"file_path": "src/a.txt"}, "tool_response": {"filePath": "src/a.txt"}}, wt1, env)
    ctx_j = json.loads(r_ctx.stdout)
    check(ctx_j.get("hookSpecificOutput", {}).get("hookEventName") == "PostToolUse" and "同伴改了 a.txt" in ctx_j["hookSpecificOutput"].get("additionalContext", ""), f"context 映射异常：{ctx_j}")
    info_e, keys_e = held_info(bin_dir, wt1, env)
    check("src/a.txt" in (info_e.get("wrote") or []) and "cc-note-a" not in keys_e, f"编辑或 ack 未结算：{info_e}")

    # Real caught-up -> PreToolUse Write Deny -> re-read -> allow
    b_path = str(wt1 / "src" / "b.txt")
    call_hook(adapter, "PostToolUse", {"hook_event_name": "PostToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Read", "tool_input": {"file_path": b_path}, "tool_response": {"file": {"startLine": 1, "numLines": 2, "totalLines": 2}}}, wt1, env)
    peer_b = "beta 1\nbeta 2 from peer\n"
    (wt2 / "src" / "b.txt").write_text(peer_b, encoding="utf-8")
    run([aigit, "-C", str(wt2), "publish"], wt2, env)
    run([aigit, "-C", str(wt2), "land"], wt2, env)
    main_oid = run(["git", "-C", str(repo), "rev-parse", "refs/aigit/main"], repo, env).stdout.strip()
    deadline = time.monotonic() + 10.0
    while (wt1 / "src" / "b.txt").read_text(encoding="utf-8") != peer_b or run(["git", "-C", str(wt1), "rev-parse", "HEAD"], wt1, env).stdout.strip() != main_oid:
        check(time.monotonic() < deadline, "wt1 未及时追平 src/b.txt")
        time.sleep(0.05)
    r_deny = call_hook(adapter, "PreToolUse", {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Write", "tool_input": {"file_path": b_path, "content": "x\n"}}, wt1, env)
    hso = json.loads(r_deny.stdout).get("hookSpecificOutput", {})
    check(hso.get("hookEventName") == "PreToolUse" and hso.get("permissionDecision") == "deny" and "src/b.txt" in hso.get("permissionDecisionReason", ""), f"deny 异常：{r_deny.stdout}")
    call_hook(adapter, "PostToolUse", {"hook_event_name": "PostToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Read", "tool_input": {"file_path": b_path}, "tool_response": {"file": {"startLine": 1, "numLines": 2, "totalLines": 2}}}, wt1, env)
    check(call_hook(adapter, "PreToolUse", {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": str(wt1), "tool_name": "Write", "tool_input": {"file_path": b_path, "content": "x\n"}}, wt1, env).stdout == "", "重读后 Write 应放行")

    # StopFailure / failed Stop keep todo; Stop Continue delivers & clears; SubagentStop; unknown hook; SessionEnd
    run_json([aigit, "-C", str(wt1), "agent", "tell", "--key", "cc-todo-1", "--todo", "--text", "修好测试再结束"], wt1, env)
    check(call_hook(adapter, "StopFailure", {"hook_event_name": "StopFailure", "session_id": sid, "cwd": str(wt1), "stop_reason": "rate_limit"}, wt1, env).stdout == "", "StopFailure 不应续行")
    check(call_hook(adapter, "Stop", {"hook_event_name": "Stop", "session_id": sid, "cwd": str(wt1), "stop_reason": "error", "background_tasks": []}, wt1, env).stdout == "", "失败 Stop 不应续行")
    check("cc-todo-1" in held_info(bin_dir, wt1, env)[1], "失败停止后应保留待办")
    stop_j = json.loads(call_hook(adapter, "Stop", {"hook_event_name": "Stop", "session_id": sid, "cwd": str(wt1), "stop_reason": "end_turn", "background_tasks": []}, wt1, env).stdout)
    check(stop_j.get("decision") == "block" and "修好测试再结束" in stop_j.get("reason", ""), f"Stop continue 异常：{stop_j}")
    check("cc-todo-1" not in held_info(bin_dir, wt1, env)[1], "Stop ack 后待办应结清")
    call_hook(adapter, "SubagentStop", {"hook_event_name": "SubagentStop", "session_id": sid, "cwd": str(wt1), "agent_id": "sub-1", "background_tasks": []}, wt1, env)
    r_unk = call_hook(adapter, "Notification", {"hook_event_name": "Notification", "session_id": sid, "cwd": str(wt1)}, wt1, env, expect_ok=False)
    check(r_unk.returncode != 0 and r_unk.stdout == "", "未知 hook 必须报错")
    call_hook(adapter, "SessionEnd", {"hook_event_name": "SessionEnd", "session_id": sid, "cwd": str(wt1)}, wt1, env)
    check(held_info(bin_dir, wt2, env)[0].get("session") == "builtin-wt2", "混用的内置 claude 会话不应受影响")


def step_upgrade_and_manual_uninstall(bin_dir: Path, adapter_v1: Path, root: Path, repo: Path, wt1: Path, wt2: Path, env: dict) -> None:
    aigit = str(bin_dir / "aigit")
    # 1. In-place upgrade changes file_stamp -> active session must re-start with SessionStart.
    call_hook(adapter_v1, "SessionStart", {"hook_event_name": "SessionStart", "session_id": "cc-s2", "cwd": str(wt1), "source": "startup"}, wt1, env)
    v2_tmp = adapter_v1.with_suffix(".v2")
    v2_tmp.write_text(adapter_v1.read_text(encoding="utf-8") + "# upgraded v2\n", encoding="utf-8")
    v2_tmp.chmod(adapter_v1.stat().st_mode)
    os.replace(str(v2_tmp), str(adapter_v1))
    check(call_hook(adapter_v1, "UserPromptSubmit", {"hook_event_name": "UserPromptSubmit", "session_id": "cc-s2", "cwd": str(wt1)}, wt1, env, expect_ok=False).returncode != 0, "升级后旧会话非 SessionStart 应被拒")
    call_hook(adapter_v1, "SessionStart", {"hook_event_name": "SessionStart", "session_id": "cc-s3", "cwd": str(wt1), "source": "startup"}, wt1, env)
    call_hook(adapter_v1, "SessionEnd", {"hook_event_name": "SessionEnd", "session_id": "cc-s3", "cwd": str(wt1)}, wt1, env)

    # 2. Path upgrade drift check: registering plugin-v2 while settings still point to plugin-v1 must fail check/install.
    adapter_v2 = copy_runtime_bundle(BUNDLE_DIR, root / "plugin-v2")
    run(["git", "-C", str(repo), "config", "--local", "aigit-agent.host.claude-code.path", str(adapter_v2)], repo, env)
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--check", "--json"], repo, env, ok=False).get("ok") is False, "路径漂移时 check 必须失败")
    for d in (repo, wt1, wt2):
        write_manual_settings(d, str(adapter_v2))
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--check", "--json"], repo, env).get("ok") is True, "更新路径后 check 应通过")

    # 3. Honest remove refusal while hooks exist -> manual removal -> clean remove -> unset.
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--remove", "--dry-run", "--json"], repo, env).get("ok") is True, "remove --dry-run 应只读成功")
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--remove", "--json"], repo, env, ok=False).get("ok") is False, "hook 仍存在时 --remove 绝不能谎报已卸载")
    for d in (repo, wt1, wt2):
        write_manual_settings(d, program=None)
    rem = run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--remove", "--json"], repo, env)
    check(rem.get("ok") is True and rem.get("changed") is False, f"手动清理后 --remove 应成功：{rem}")
    cfg_after = json.loads((repo / ".claude" / "settings.json").read_text(encoding="utf-8"))
    check(cfg_after.get("user") is True and "SessionStart" in cfg_after.get("hooks", {}), "手动卸载后用户配置与内置 hook 应保留")
    check(run(["git", "-C", str(repo), "config", "--local", "--get", "aigit-agent.host.claude-code.path"], repo, env).stdout.strip() == str(adapter_v2), "remove 必须保留本地登记键")

    run(["git", "-C", str(repo), "config", "--local", "--unset-all", "aigit-agent.host.claude-code.path"], repo, env)
    check(run_json([aigit, "-C", str(repo), "setup", "--host", "claude-code", "--check", "--json"], repo, env, ok=False).get("error") == "host_not_registered", "撤登记后应报 host_not_registered")
    check(run([str(bin_dir / "aigit-agent"), "hook", "claude", "SessionStart"], wt1, env, inp=json.dumps({"hook_event_name": "SessionStart", "session_id": "builtin-final", "cwd": str(wt1)})).returncode == 0, "撤除后内置 claude 应照常工作")


def main() -> int:
    ap = argparse.ArgumentParser(description="Offline end-to-end smoke for claude-code external host bundle")
    ap.add_argument("--bin-dir", required=True, help="Directory with prebuilt aigit, aigit-agent, aigit-setup")
    ap.add_argument("--json", action="store_true", help="Emit JSON summary")
    ap.add_argument("--keep-temp", action="store_true", help="Keep isolated temporary directory")
    args = ap.parse_args()

    bin_dir = Path(args.bin_dir).resolve()
    for name in REQUIRED_BINS:
        exe = bin_dir / (f"{name}.exe" if os.name == "nt" else name)
        check(exe.is_file() and os.access(exe, os.X_OK), f"缺少可执行文件：{exe}")

    root = Path(tempfile.mkdtemp(prefix="aigit-claude-host-smoke-"))
    try:
        home, repo = root / "home", root / "repo"
        home.mkdir()
        adapter_v1 = copy_runtime_bundle(BUNDLE_DIR, root / "plugin-v1")
        env = build_env(bin_dir, root, home)

        wt1, wt2 = step_init_and_verify_setup_states(bin_dir, adapter_v1, root, repo, home, env)
        step_hooks_and_builtin_coexistence(bin_dir, adapter_v1, root, repo, wt1, wt2, env)
        step_upgrade_and_manual_uninstall(bin_dir, adapter_v1, root, repo, wt1, wt2, env)

        summary = {
            "ok": True,
            "host_id": "claude-code",
            "bin_dir": str(bin_dir),
            "steps": ["setup_readonly_states", "hooks_and_builtin_coexistence", "upgrade_and_manual_uninstall"],
        }
        print(json.dumps(summary, ensure_ascii=False) if args.json else f"claude-host smoke OK: {', '.join(summary['steps'])}")
        return 0
    except SmokeError as err:
        if args.json:
            print(json.dumps({"ok": False, "error": str(err)}, ensure_ascii=False))
        else:
            sys.stderr.write(f"claude-host smoke FAILED: {err}\n")
        return 1
    finally:
        if not args.keep_temp:
            shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
