#!/usr/bin/env python3
"""Black-box reverse-wake smoke test for `adapters/claude/examples/claude-code.rs`.

Copies prebuilt `aigit`, `aigit-agent`, and `examples/claude-code` into an isolated
temporary directory and verifies reverse `wake` through the real base across both
Git modes (`lib` and `AIGIT_NO_LIB=1`) without touching real Claude sessions:
  1. Idle session + `aigit agent tell --todo` wakes over local Unix socket with
     exact `auth` + `user` JSON lines, clears `held` and `idle`, records `woken.ok=true`,
     and does not repeat on the follow-up `Stop`.
  2. Active `background_tasks` skips wake; busy session registration (after unconfirmed
     `Stop` without `background_tasks`) refuses wake (`Failed`), writes 0 socket messages,
     preserves `held` & `idle`, then delivers via normal `PostToolUse` hook with ack.
  3. Mismatched `sessionId` registration refuses wake (`Failed`), writes 0 socket messages,
     preserves `held` & `idle`, then delivers via normal `Stop` hook with ack.
  4. Dead socket + custom `CLAUDE_CONFIG_DIR` persisted across processes: fails cleanly
     when socket is dead, then wakes via real `on-event` (`main_advanced` from sibling
     worktree landing) once socket is listening and session is idle.
  5. Switch `current` while an old Stop is starting the base. Only the new
     program can take a todo queued after reopening the same session ID.

Usage:
  python3 smoke_wake.py --bin-dir /path/to/target/debug [--git-mode auto|lib|no-lib|both] [--json] [--keep-temp]
"""

import argparse
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.dont_write_bytecode = True
CLAUDE_HOST_DIR = Path(__file__).resolve().parents[3] / "examples" / "claude-host"
if str(CLAUDE_HOST_DIR) not in sys.path:
    sys.path.insert(0, str(CLAUDE_HOST_DIR))

from smoke_parity import HostSide, env_for_git_mode, resolve_git_modes  # noqa: E402
from smoke_support import SmokeError, call_hook, check, held_info, run, run_json  # noqa: E402


class FakeClaudeSocket:
    """Minimal local Unix socket server mimicking Claude Code's messaging socket."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._lock = threading.Lock()
        self._conns: list[list[dict]] = []
        self._stop = threading.Event()
        if path.exists():
            path.unlink()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(path))
        self._srv.listen(8)
        self._srv.settimeout(0.05)
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()

    def _serve(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                conn.settimeout(2.0)
                chunks: list[bytes] = []
                while True:
                    try:
                        data = conn.recv(4096)
                    except OSError:
                        break
                    if not data:
                        break
                    chunks.append(data)
                raw = b"".join(chunks).decode("utf-8", errors="replace")
                lines = []
                for ln in raw.splitlines():
                    if not ln.strip():
                        continue
                    try:
                        lines.append(json.loads(ln))
                    except json.JSONDecodeError:
                        lines.append({"_invalid_json": ln})
                with self._lock:
                    self._conns.append(lines)

    def take(self) -> list[list[dict]]:
        with self._lock:
            out = list(self._conns)
            self._conns.clear()
            return out

    def wait_take(self, expected: int, timeout: float = 10.0) -> list[list[dict]]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                if len(self._conns) >= expected:
                    out = list(self._conns)
                    self._conns.clear()
                    return out
            time.sleep(0.03)
        return self.take()

    def close(self) -> None:
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._thread.join(timeout=2.0)
        if self.path.exists():
            try:
                self.path.unlink()
            except OSError:
                pass

    def __enter__(self) -> "FakeClaudeSocket":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()


def copy_bins(src_bin_dir: Path, dst_bin_dir: Path) -> tuple[Path, Path]:
    """Copy aigit, aigit-agent, and examples/claude-code into an isolated temp bin dir."""
    dst_examples = dst_bin_dir / "examples"
    dst_examples.mkdir(parents=True, exist_ok=True)
    mapping = (
        (src_bin_dir / "aigit", dst_bin_dir / "aigit"),
        (src_bin_dir / "aigit-agent", dst_bin_dir / "aigit-agent"),
        (src_bin_dir / "examples" / "claude-code", dst_examples / "claude-code"),
    )
    for src, dst in mapping:
        check(src.is_file() and os.access(src, os.X_OK), f"缺少可执行文件：{src}")
        shutil.copy2(src, dst)
        dst.chmod(dst.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return dst_bin_dir, dst_examples / "claude-code"


def write_session_reg(
    sessions_dir: Path, pid: int, session_id: str, sock: Path, status: str, cwd: Path,
) -> None:
    sessions_dir.mkdir(parents=True, exist_ok=True)
    body = {
        "sessionId": session_id,
        "cwd": str(cwd),
        "messagingSocketPath": str(sock),
        "status": status,
        "procStart": 1_700_000_000,
    }
    (sessions_dir / f"{pid}.json").write_text(json.dumps(body), encoding="utf-8")


def setup_workspace(
    bin_dir: Path, adapter: Path, case_dir: Path, env: dict, connect_peer: bool = False,
) -> tuple[Path, Path, Path | None]:
    side = HostSide("claude-code", bin_dir, case_dir, env, adapter)
    peer = None
    if connect_peer:
        peer = case_dir / "wt2"
        run([side.aigit, "-C", str(side.repo), "connect", str(peer)], side.repo, env)
    return side.repo, side.wt, peer


def bind_idle(
    adapter: Path, wt: Path, env: dict, sid: str, sock: Path, token: str,
    config_dir: Path | None = None, include_bg_tasks: bool = True,
) -> None:
    hook_env = dict(env, CLAUDE_CODE_MESSAGING_SOCKET=str(sock), CLAUDE_CODE_MESSAGING_TOKEN=token)
    if config_dir is not None:
        hook_env["CLAUDE_CONFIG_DIR"] = str(config_dir)
    call_hook(adapter, "SessionStart", {
        "hook_event_name": "SessionStart", "session_id": sid, "cwd": str(wt), "source": "startup",
    }, wt, hook_env)
    stop_payload: dict = {
        "hook_event_name": "Stop", "session_id": sid, "cwd": str(wt), "stop_hook_active": False,
    }
    if include_bg_tasks:
        stop_payload["background_tasks"] = []
    # Omit messaging env on Stop to verify SessionStart's wake_to persists via WakeWitness::Keep.
    res = call_hook(adapter, "Stop", stop_payload, wt, env)
    check(res.stdout == "", f"干净 Stop 不应输出回复：{res.stdout!r}")


def tell_todo(bin_dir: Path, wt: Path, env: dict, key: str, text: str, path: str | None = None) -> None:
    args = [str(bin_dir / "aigit"), "-C", str(wt), "agent", "tell", "--key", key, "--todo"]
    if path is not None:
        args.extend(["--path", path])
    args.extend(["--text", text])
    res = run_json(args, wt, env)
    check(res.get("ok") is True, f"agent tell {key} 失败：{res}")


def assert_wake_payload(conns: list[list[dict]], token: str, expected_text: str, label: str) -> None:
    check(len(conns) == 1, f"{label} 期望收到 1 次连接，实际 {len(conns)}：{conns}")
    lines = conns[0]
    check(len(lines) == 2, f"{label} 期望 2 行 JSON（auth + user），实际：{lines}")
    check(lines[0] == {"type": "auth", "token": token}, f"{label} auth 行不符：{lines[0]}")
    expected_user = {
        "type": "user",
        "from": "aigit-agent",
        "message": {"role": "user", "content": f"aigit 转交：{expected_text}"},
    }
    check(lines[1] == expected_user, f"{label} user 行不符：{lines[1]}")


def case_idle_tell_wake(bin_dir: Path, adapter: Path, root: Path, home: Path, env: dict) -> str:
    _, wt, _ = setup_workspace(bin_dir, adapter, root / "c1", env)
    sock = root / "c1.sock"
    tok = "tok-idle-01"
    with FakeClaudeSocket(sock) as fake:
        write_session_reg(home / ".claude" / "sessions", 4101, "cc-idle", sock, "idle", wt)
        bind_idle(adapter, wt, env, "cc-idle", sock, tok)
        st0, keys0 = held_info(bin_dir, wt, env)
        check(st0.get("session") == "cc-idle" and isinstance(st0.get("idle"), int) and not keys0, f"空闲前状态异常：{st0}")

        tell_todo(bin_dir, wt, env, "w-idle", "空闲唤醒交付检查")
        assert_wake_payload(fake.wait_take(1), tok, "空闲唤醒交付检查", "idle_tell_wake")

        st1, keys1 = held_info(bin_dir, wt, env)
        woken1 = st1.get("woken") or {}
        check(woken1.get("ok") is True and woken1.get("why") == "", f"woken 状态异常：{st1}")
        check(st1.get("idle") is None and not keys1, f"唤醒成功后应清 idle 与 held：{st1}")

        # Follow-up Stop after the woken turn must stay quiet (never repeat delivered todo).
        r_after = call_hook(adapter, "Stop", {
            "hook_event_name": "Stop", "session_id": "cc-idle", "cwd": str(wt),
            "stop_hook_active": False, "background_tasks": [],
        }, wt, env)
        check(r_after.stdout == "", f"已唤醒交付的待办不应在后续 Stop 重复：{r_after.stdout!r}")
    return "idle_tell_wake"


def case_busy_then_hook_delivery(bin_dir: Path, adapter: Path, root: Path, home: Path, env: dict) -> str:
    _, wt, _ = setup_workspace(bin_dir, adapter, root / "c2", env)
    sock = root / "c2.sock"
    with FakeClaudeSocket(sock) as fake:
        write_session_reg(home / ".claude" / "sessions", 4102, "cc-busy", sock, "busy", wt)
        # End turn without background_tasks (unconfirmed idle): external checks_idle=true
        # must invoke adapter wake, which inspects session status="busy" and refuses cleanly.
        bind_idle(adapter, wt, env, "cc-busy", sock, "tok-busy", include_bg_tasks=False)
        tell_todo(bin_dir, wt, env, "w-busy", "忙碌时改走普通 PostToolUse 交付", path="src/a.txt")
        check(not fake.take(), "会话为 busy 时不得向 Unix socket 写入")

        st, keys = held_info(bin_dir, wt, env)
        woken = st.get("woken") or {}
        check(woken.get("ok") is False and "busy" in woken.get("why", ""), f"busy 失败记录异常：{st}")
        check(isinstance(st.get("idle"), int) and keys == {"w-busy"}, f"busy 明确失败后应保留 idle 与待办：{st}")
        check(st["held"][0].get("wake_unconfirmed") is False, f"明确失败不应标 wake_unconfirmed：{st}")

        # Deliver retained path-attached todo via normal PostToolUse hook and verify ack clears held.
        (wt / "src" / "a.txt").write_text("alpha 1\nalpha 2 edited\n", encoding="utf-8")
        r_edit = call_hook(adapter, "PostToolUse", {
            "hook_event_name": "PostToolUse", "session_id": "cc-busy", "cwd": str(wt),
            "tool_name": "Edit", "tool_input": {"file_path": "src/a.txt"},
            "tool_response": {"filePath": "src/a.txt"},
        }, wt, env)
        hso = json.loads(r_edit.stdout).get("hookSpecificOutput", {})
        check(
            hso.get("hookEventName") == "PostToolUse"
            and "忙碌时改走普通 PostToolUse 交付" in hso.get("additionalContext", ""),
            f"PostToolUse 补交异常：{r_edit.stdout!r}",
        )
        check(not held_info(bin_dir, wt, env)[1], "PostToolUse 回执确认后待办应结清")

        # Even if registration flips to idle, Stop with active background_tasks keeps session busy and skips wake.
        write_session_reg(home / ".claude" / "sessions", 4102, "cc-busy", sock, "idle", wt)
        r_bg = call_hook(adapter, "Stop", {
            "hook_event_name": "Stop", "session_id": "cc-busy", "cwd": str(wt),
            "stop_hook_active": False, "background_tasks": [{"id": "bg-1"}],
        }, wt, env)
        check(r_bg.stdout == "", f"存在后台任务时 Stop 不应续行：{r_bg.stdout!r}")
        tell_todo(bin_dir, wt, env, "w-bg", "后台未完不唤醒")
        check(not fake.take(), "存在 background_tasks 时不得向 Unix socket 写入")
        st_bg, keys_bg = held_info(bin_dir, wt, env)
        check(st_bg.get("idle") is None and keys_bg == {"w-bg"}, f"后台未完应保持非空闲并保留待办：{st_bg}")
    return "busy_then_hook_delivery"


def case_session_mismatch_then_hook_delivery(bin_dir: Path, adapter: Path, root: Path, home: Path, env: dict) -> str:
    _, wt, _ = setup_workspace(bin_dir, adapter, root / "c3", env)
    sock = root / "c3.sock"
    with FakeClaudeSocket(sock) as fake:
        write_session_reg(home / ".claude" / "sessions", 4103, "cc-after-clear", sock, "idle", wt)
        bind_idle(adapter, wt, env, "cc-before-clear", sock, "tok-mismatch")
        tell_todo(bin_dir, wt, env, "w-mismatch", "会话不匹配时改走普通 hook")
        check(not fake.take(), "sessionId 不匹配时不得向 Unix socket 写入")

        st, keys = held_info(bin_dir, wt, env)
        woken = st.get("woken") or {}
        check(woken.get("ok") is False and "会话号不符" in woken.get("why", ""), f"不匹配失败记录异常：{st}")
        check(isinstance(st.get("idle"), int) and keys == {"w-mismatch"}, f"不匹配明确失败后应保留 idle 与待办：{st}")
        check(st["held"][0].get("wake_unconfirmed") is False, f"不匹配明确失败不应标 wake_unconfirmed：{st}")

        r_stop = call_hook(adapter, "Stop", {
            "hook_event_name": "Stop", "session_id": "cc-before-clear", "cwd": str(wt),
            "stop_hook_active": False, "background_tasks": [],
        }, wt, env)
        reply = json.loads(r_stop.stdout)
        check(reply.get("decision") == "block" and "会话不匹配时改走普通 hook" in reply.get("reason", ""), f"Stop 补交异常：{reply}")
        check(not held_info(bin_dir, wt, env)[1], "Stop 回执确认后待办应结清")
    return "session_mismatch_then_hook_delivery"


def case_config_dir_dead_socket_then_on_event_wake(bin_dir: Path, adapter: Path, root: Path, env: dict) -> str:
    _, wt, wt2 = setup_workspace(bin_dir, adapter, root / "c4", env, connect_peer=True)
    assert wt2 is not None
    custom_cfg = root / "c4-cfg"
    sock = root / "c4.sock"
    tok = "tok-cfg-event"
    # Create a stale (unbound) socket file first.
    tmp_srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    tmp_srv.bind(str(sock))
    tmp_srv.close()
    check(sock.exists(), "应存在失效套接字文件")

    write_session_reg(custom_cfg / "sessions", 4104, "cc-cfg", sock, "idle", wt)
    bind_idle(adapter, wt, env, "cc-cfg", sock, tok, config_dir=custom_cfg)
    tell_todo(bin_dir, wt, env, "w-event", "跨进程 config_dir 与 on-event 唤醒")

    st_dead, keys_dead = held_info(bin_dir, wt, env)
    woken_dead = st_dead.get("woken") or {}
    check(woken_dead.get("ok") is False and bool(woken_dead.get("why")), f"失效套接字应记录失败：{st_dead}")
    check(isinstance(st_dead.get("idle"), int) and keys_dead == {"w-event"}, f"失效套接字后应保留 idle 与待办：{st_dead}")

    # Start listening on the same socket and trigger real `on-event` via a sibling worktree landing.
    with FakeClaudeSocket(sock) as fake:
        aigit = str(bin_dir / "aigit")
        (wt2 / "src" / "b.txt").write_text("beta 1\nbeta 2 peer landed\n", encoding="utf-8")
        run([aigit, "-C", str(wt2), "publish"], wt2, env)
        run([aigit, "-C", str(wt2), "land"], wt2, env)

        conns = fake.wait_take(1, timeout=10.0)
        assert_wake_payload(conns, tok, "跨进程 config_dir 与 on-event 唤醒", "on_event_wake")
        deadline = time.monotonic() + 5.0
        while True:
            st_ok, keys_ok = held_info(bin_dir, wt, env)
            if (st_ok.get("woken") or {}).get("ok") is True and st_ok.get("idle") is None and not keys_ok:
                break
            check(time.monotonic() < deadline, f"on-event 唤醒后状态未收敛：{st_ok}")
            time.sleep(0.05)
    return "config_dir_dead_socket_then_on_event_wake"


def case_switch_during_stop(bin_dir: Path, adapter: Path, root: Path, env: dict) -> str:
    case = root / "c5"
    case.mkdir()
    current, new = case / "current", case / "v2"
    current.symlink_to(adapter)
    shutil.copy2(adapter, new)
    check(not current.samefile(new), "切换测试需要两份不同的程序文件")
    _, wt, _ = setup_workspace(bin_dir, current, case / "ws", env)
    start = dict(hook_event_name="SessionStart", session_id="s1", cwd=str(wt), source="startup")
    stop = dict(hook_event_name="Stop", session_id="s1", cwd=str(wt),
                stop_hook_active=False, background_tasks=[])
    call_hook(current, "SessionStart", start, wt, env)

    # Stop has resolved argv[0] but the base has not yet looked up the registration.
    gate = case / "wait"
    gate.write_text(f"#!{sys.executable}\n" + """\
import os, sys, time
from pathlib import Path
root = Path(__file__).parent
(root / "ready").touch()
deadline = time.monotonic() + 20
while not (root / "go").exists():
    if time.monotonic() >= deadline:
        sys.exit(124)
    time.sleep(0.01)
base = os.environ["AIGIT_AGENT_BIN"] = os.environ["REAL_AGENT_BIN"]
os.execv(base, [base, *sys.argv[1:]])
""", encoding="utf-8")
    gate.chmod(0o755)
    delayed = dict(env, REAL_AGENT_BIN=env["AIGIT_AGENT_BIN"], AIGIT_AGENT_BIN=str(gate))
    text = "仅供新版领取的待办"
    with ThreadPoolExecutor(max_workers=1) as pool:
        old = pool.submit(subprocess.run, [str(current), "hook", "Stop"], cwd=wt,
                          env=delayed, input=json.dumps(stop), text=True, capture_output=True, timeout=30)
        try:
            deadline = time.monotonic() + 10
            while not (case / "ready").exists():
                check(not old.done() and time.monotonic() < deadline, "未能暂停旧版 Stop")
                time.sleep(0.01)
            (case / "next").symlink_to(new)
            os.replace(case / "next", current)
            call_hook(current, "SessionStart", start, wt, env)
            tell_todo(bin_dir, wt, env, "v2", text)
        finally:
            (case / "go").touch()
        result = old.result()
    check(result.returncode != 0 and "切换" in result.stderr and text not in result.stdout,
          f"切换前的 Stop 应被拒绝，实际收到 {result!r}")
    check(held_info(bin_dir, wt, env)[1] == {"v2"}, "旧版调用误结算了待办")
    reply = json.loads(call_hook(current, "Stop", stop, wt, env).stdout)
    check(reply.get("decision") == "block" and text in reply["reason"], f"新版未接到待办 {reply}")
    check(not held_info(bin_dir, wt, env)[1], "新版确认后待办未结清")
    return "switch_during_stop"


def run_mode(bin_dir: Path, adapter: Path, root: Path, git_mode: str) -> list[str]:
    mode_dir = root / f"m-{git_mode[0]}"
    home = mode_dir / "home"
    home.mkdir(parents=True)
    env = env_for_git_mode(bin_dir, mode_dir, home, git_mode)
    return [
        case_idle_tell_wake(bin_dir, adapter, mode_dir, home, env),
        case_busy_then_hook_delivery(bin_dir, adapter, mode_dir, home, env),
        case_session_mismatch_then_hook_delivery(bin_dir, adapter, mode_dir, home, env),
        case_config_dir_dead_socket_then_on_event_wake(bin_dir, adapter, mode_dir, env),
        case_switch_during_stop(bin_dir, adapter, mode_dir, env),
    ]


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Black-box reverse-wake smoke for adapters/claude/examples/claude-code")
    ap.add_argument("--bin-dir", required=True, help="Directory with prebuilt aigit, aigit-agent, examples/claude-code")
    ap.add_argument("--git-mode", choices=("auto", "lib", "no-lib", "both"), default="auto")
    ap.add_argument("--json", action="store_true", help="Emit JSON summary")
    ap.add_argument("--keep-temp", action="store_true", help="Keep isolated temporary directory")
    args = ap.parse_args(argv)

    if os.name != "posix":
        msg = "此烟测仅在支持本地 Unix socket 的 POSIX 平台运行"
        print(json.dumps({"ok": False, "error": msg}, ensure_ascii=False)) if args.json else sys.stderr.write(f"claude-code wake smoke FAILED: {msg}\n")
        return 1

    modes = resolve_git_modes(args.git_mode)
    root = Path(tempfile.mkdtemp(prefix="ccw-"))
    try:
        bin_dir, adapter = copy_bins(Path(args.bin_dir).resolve(), root / "bin")
        runs = {mode: run_mode(bin_dir, adapter, root, mode) for mode in modes}
        summary = {"ok": True, "host_id": "claude-code", "git_modes": list(modes), "runs": runs}
        print(json.dumps(summary, ensure_ascii=False) if args.json else f"claude-code wake smoke OK ({', '.join(modes)})")
        return 0
    except SmokeError as err:
        if args.json:
            print(json.dumps({"ok": False, "error": str(err)}, ensure_ascii=False))
        else:
            sys.stderr.write(f"claude-code wake smoke FAILED: {err}\n")
        return 1
    finally:
        if args.keep_temp:
            sys.stderr.write(f"kept temp dir: {root}\n")
        else:
            shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
