#!/usr/bin/env python3
"""Parity replay comparing built-in `claude` vs standalone `claude-code`.

Runs identical Claude Code hook facts in isolated temporary repositories against
real prebuilt `aigit` and `aigit-agent` binaries (no real host) and checks exact
user-visible parity across both Git modes (`lib` and `AIGIT_NO_LIB=1`):
  1. `Edit` triggers path-attached todo (`PostToolUse` context) & clears it
  2. Unrelated file `Edit` stays silent and keeps the todo held
  3. `Stop` never repeats an already-delivered todo (whether delivered by `Edit`
     or an earlier `Stop`) and lands identical trunk content
  4. `SessionStart` session switch drains prior holds, re-emits one-time session
     reminder, keeps finished todos cleared, and preserves unfinished todos

Usage:
  python3 smoke_parity.py --bin-dir /path/to/target/debug \
      [--adapter /abs/path/to/adapter] [--lineage] \
      [--git-mode auto|lib|no-lib|both] [--json] [--keep-temp]
"""

import argparse
import json
import os
import shutil
import sys
import tempfile
import time
from collections.abc import Mapping
from pathlib import Path

from smoke import BUNDLE_DIR, build_env, copy_runtime_bundle
from smoke_lineage import step_lineage_on_demand_replay
from smoke_support import SmokeError, call_hook, check, held_info, init_repo, run, run_json

REQUIRED_BINS = ("aigit", "aigit-agent")


def resolve_git_modes(cli_mode: str, environ: Mapping[str, str] | None = None) -> tuple[str, ...]:
    if cli_mode == "both":
        return ("lib", "no-lib")
    if cli_mode in ("lib", "no-lib"):
        return (cli_mode,)
    check(cli_mode == "auto", f"未知 --git-mode：{cli_mode!r}")
    env_map = os.environ if environ is None else environ
    if "AIGIT_NO_LIB" not in env_map:
        return ("lib", "no-lib")
    raw = env_map["AIGIT_NO_LIB"].strip().lower()
    return ("lib",) if raw in ("", "0", "false") else ("no-lib",)


def _bin_exe(bin_dir: Path, name: str) -> Path:
    return bin_dir / (f"{name}.exe" if os.name == "nt" else name)


def resolve_adapter(raw: str) -> Path:
    check(isinstance(raw, str) and bool(raw.strip()), "--adapter 路径不能为空")
    candidate = Path(raw).absolute()
    check(candidate.exists(), f"--adapter 不存在：{candidate}")
    check(not candidate.is_dir(), f"--adapter 不能是目录：{candidate}")
    check(candidate.is_file(), f"--adapter 不是普通可执行文件：{candidate}")
    check(os.access(candidate, os.X_OK), f"--adapter 不可执行：{candidate}")
    return candidate


def env_for_git_mode(bin_dir: Path, root: Path, home: Path, git_mode: str) -> dict:
    bin_dir = bin_dir.resolve()
    env = build_env(bin_dir, root, home)
    env["AIGIT_AGENT_BIN"] = str(_bin_exe(bin_dir, "aigit-agent"))
    if git_mode == "no-lib":
        env["AIGIT_NO_LIB"] = "1"
    else:
        env.pop("AIGIT_NO_LIB", None)
    return env


def _normalize_held(entry: dict) -> list[dict]:
    items = []
    for raw in entry.get("held", []):
        check(isinstance(raw, dict), f"held 条目非对象：{raw!r}")
        items.append({
            "key": raw.get("key"),
            "todo": raw.get("todo"),
            "paths": list(raw.get("paths") or []),
            "text": raw.get("text"),
            "reason": raw.get("reason"),
            "from": raw.get("from"),
            "owner": raw.get("owner"),
            "sent": raw.get("sent"),
            "wake_unconfirmed": raw.get("wake_unconfirmed"),
        })
    items.sort(key=lambda item: (str(item.get("key") or ""), str(item.get("text") or "")))
    return items


def _normalize_alarms(entry: dict) -> list[dict]:
    items = [
        {"kind": raw.get("kind"), "text": raw.get("text")}
        for raw in entry.get("alarms", [])
        if isinstance(raw, dict)
    ]
    items.sort(key=lambda item: (str(item.get("kind") or ""), str(item.get("text") or "")))
    return items


def _parse_hook_stdout(stdout: str, host: str, step: str) -> dict | None:
    if not stdout.strip():
        check(stdout == "", f"{host} {step} 输出空白字符而非空串：{stdout!r}")
        return None
    try:
        data = json.loads(stdout)
    except json.JSONDecodeError as err:
        raise SmokeError(f"{host} {step} 输出非合法 JSON：{err}\nstdout={stdout!r}") from err
    check(isinstance(data, dict), f"{host} {step} 输出顶层非 JSON 对象：{data!r}")
    return data


def _extract_agent_trailer(commit_msg: str) -> str | None:
    for line in commit_msg.splitlines():
        if line.startswith("Aigit-Agent:"):
            return line.split(":", 1)[1].strip()
    return None


class HostSide:
    """Isolated temp repository + worktree driven by built-in `claude` or `claude-code`."""

    def __init__(self, label: str, bin_dir: Path, repo_root: Path, env: dict, adapter: Path | None):
        self.label = label
        self.bin_dir = bin_dir
        self.env = env
        self.adapter = adapter
        self.repo = repo_root / "repo"
        self.wt = repo_root / "wt"
        self._init_repo()

    @property
    def aigit(self) -> str:
        return str(_bin_exe(self.bin_dir, "aigit"))

    def _init_repo(self) -> None:
        init_repo(self.repo, self.env)
        init_res = run_json([self.aigit, "-C", str(self.repo), "init", "--json"], self.repo, self.env)
        check(init_res.get("ok") is True, f"{self.label} aigit init 失败：{init_res}")
        ins_res = run_json([self.aigit, "-C", str(self.repo), "agent", "install", "--json"], self.repo, self.env)
        check(ins_res.get("ok") is True, f"{self.label} agent install 失败：{ins_res}")
        run([self.aigit, "-C", str(self.repo), "connect", str(self.wt)], self.repo, self.env)
        if self.adapter is not None:
            run(
                ["git", "-C", str(self.repo), "config", "--local", "aigit-agent.host.claude-code.path", str(self.adapter)],
                self.repo, self.env,
            )

    def tell_todo(self, key: str, text: str, paths: list[str] | None = None) -> None:
        args = [self.aigit, "-C", str(self.wt), "agent", "tell", "--key", key, "--todo"]
        for path in paths or ():
            args.extend(["--path", path])
        args.extend(["--text", text])
        res = run_json(args, self.wt, self.env)
        check(res.get("ok") is True, f"{self.label} agent tell {key} 失败：{res}")

    def snapshot_state(self) -> dict:
        entry, _ = held_info(self.bin_dir, self.wt, self.env)
        holds_res = run_json([self.aigit, "-C", str(self.wt), "hold", "--json"], self.wt, self.env)
        check(holds_res.get("ok") is True, f"{self.label} aigit hold 失败：{holds_res}")
        return {
            "session": entry.get("session"),
            "session_ended": entry.get("session_ended") is not None,
            "idle": entry.get("idle") is not None,
            "held": _normalize_held(entry),
            "wrote": sorted(entry.get("wrote") or []),
            "alarms": _normalize_alarms(entry),
            "holds": len(holds_res.get("holds") or []),
        }

    def invoke_hook(self, step: str, hook: str, payload: dict) -> dict:
        full = {"hook_event_name": hook, "cwd": str(self.wt), **payload}
        if self.adapter is None:
            res = run(
                [str(_bin_exe(self.bin_dir, "aigit-agent")), "hook", "claude", hook],
                self.wt, self.env, inp=json.dumps(full), ok=False,
            )
        else:
            res = call_hook(self.adapter, hook, full, self.wt, self.env, expect_ok=False)
        reply = _parse_hook_stdout(res.stdout, self.label, step) if res.returncode == 0 else None
        # Stop can enqueue a landing. The live change's wrote list disappears
        # after follow closes the change. An empty queue alone is too early.
        if hook == "Stop" and res.returncode == 0:
            self.wait_for_close()
        obs = {"returncode": res.returncode, "reply": reply, **self.snapshot_state()}
        if res.returncode != 0:
            obs["stderr"] = res.stderr.strip()
        return obs

    def edit_file(self, step: str, session_id: str, rel: str, content: str, abs_path: bool = False) -> dict:
        target = self.wt / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
        reported = str(target) if abs_path else rel
        return self.invoke_hook(
            step, "PostToolUse",
            {
                "session_id": session_id,
                "tool_name": "Edit",
                "tool_input": {"file_path": reported},
                "tool_response": {"filePath": reported},
            },
        )

    def wait_for_close(self) -> dict:
        deadline = time.monotonic() + 15.0
        while True:
            st = run_json([self.aigit, "-C", str(self.wt), "status", "--no-plugins", "--json"], self.wt, self.env)
            check(st.get("ok") is True and st.get("workdir") and "status" in st, f"状态响应异常：{st}")
            if st["status"] is None and st.get("behind") is False:
                return st
            check(time.monotonic() < deadline, f"{self.label} 轮末落地或跟随超时：{st}")
            time.sleep(0.05)

    def settle_and_read_main(self, paths: tuple[str, ...]) -> dict:
        st = self.wait_for_close()
        unpublished = st.get("unpublished") or {}
        files = {
            rel: run(["git", "-C", str(self.repo), "show", f"refs/aigit/main:{rel}"], self.repo, self.env).stdout
            for rel in paths
        }
        msg = run(["git", "-C", str(self.repo), "log", "-1", "--format=%B", "refs/aigit/main"], self.repo, self.env).stdout
        return {
            "files": files,
            "unlanded": any(unpublished.get(key) != 0 for key in ("files", "commits")),
            "last_agent": _extract_agent_trailer(msg),
        }


def compare_observations(
    scenario: str,
    git_mode: str,
    step: str,
    fact: str,
    builtin_obs: dict,
    external_obs: dict,
) -> dict:
    diffs: dict[str, dict] = {}
    for key in sorted(set(builtin_obs) | set(external_obs)):
        if key not in builtin_obs or key not in external_obs or builtin_obs[key] != external_obs[key]:
            diffs[key] = {"claude": builtin_obs.get(key), "claude-code": external_obs.get(key)}
    if diffs:
        report = json.dumps(
            {
                "scenario": scenario,
                "git_mode": git_mode,
                "step": step,
                "fact": fact,
                "diffs": diffs,
            },
            ensure_ascii=False,
            indent=2,
        )
        raise SmokeError(f"内置 claude 与独立 claude-code 行为不一致（最小复现）：\n{report}")
    return builtin_obs


def compare_trunk(
    scenario: str,
    git_mode: str,
    step: str,
    expected_sid: str,
    builtin_trunk: dict,
    external_trunk: dict,
) -> dict:
    b_cmp = {k: v for k, v in builtin_trunk.items() if k != "last_agent"}
    e_cmp = {k: v for k, v in external_trunk.items() if k != "last_agent"}
    compare_observations(scenario, git_mode, step, f"settle trunk after {expected_sid}", b_cmp, e_cmp)
    check(
        builtin_trunk["last_agent"] == f"claude/{expected_sid}",
        f"[{git_mode}/{scenario}/{step}] 内置 claude 主干作者异常：{builtin_trunk['last_agent']!r}",
    )
    check(
        external_trunk["last_agent"] == f"claude-code/{expected_sid}",
        f"[{git_mode}/{scenario}/{step}] 独立 claude-code 主干作者异常：{external_trunk['last_agent']!r}",
    )
    return b_cmp


class ParityPair:
    """Drives built-in `claude` and standalone `claude-code` in lockstep and records verified steps."""

    def __init__(self, scenario: str, git_mode: str, builtin: HostSide, external: HostSide):
        self.scenario = scenario
        self.git_mode = git_mode
        self.builtin = builtin
        self.external = external
        self.steps: list[str] = []

    def tell_todo(self, step: str, key: str, text: str, paths: list[str] | None = None) -> dict:
        self.builtin.tell_todo(key, text, paths)
        self.external.tell_todo(key, text, paths)
        self.steps.append(step)
        return compare_observations(
            self.scenario, self.git_mode, step, f"tell --todo --key {key} paths={paths or []}",
            self.builtin.snapshot_state(), self.external.snapshot_state(),
        )

    def hook(self, step: str, hook: str, payload: dict) -> dict:
        b = self.builtin.invoke_hook(step, hook, payload)
        e = self.external.invoke_hook(step, hook, payload)
        self.steps.append(step)
        obs = compare_observations(
            self.scenario, self.git_mode, step, f"{hook} {json.dumps(payload, ensure_ascii=False)}", b, e,
        )
        check(obs["returncode"] == 0, f"[{self.git_mode}/{self.scenario}/{step}] hook 非零退出：{obs}")
        return obs

    def edit(self, step: str, session_id: str, rel: str, content: str, abs_path: bool = False) -> dict:
        b = self.builtin.edit_file(step, session_id, rel, content, abs_path=abs_path)
        e = self.external.edit_file(step, session_id, rel, content, abs_path=abs_path)
        self.steps.append(step)
        obs = compare_observations(
            self.scenario, self.git_mode, step, f"Edit {rel} (session={session_id}, abs={abs_path})", b, e,
        )
        check(obs["returncode"] == 0, f"[{self.git_mode}/{self.scenario}/{step}] Edit hook 非零退出：{obs}")
        return obs

    def settle_trunk(self, step: str, expected_sid: str, paths: tuple[str, ...]) -> dict:
        b_trunk = self.builtin.settle_and_read_main(paths)
        e_trunk = self.external.settle_and_read_main(paths)
        self.steps.append(step)
        return compare_trunk(self.scenario, self.git_mode, step, expected_sid, b_trunk, e_trunk)

    def summary(self) -> dict:
        return {"scenario": self.scenario, "steps": len(self.steps), "ok": True}


def _reply_context(obs: dict, expected_hook: str, label: str) -> str:
    reply = obs.get("reply")
    check(isinstance(reply, dict), f"{label} 期望 Context 回复，实际={reply!r}")
    hso = reply.get("hookSpecificOutput") or {}
    check(hso.get("hookEventName") == expected_hook, f"{label} hookEventName 异常：{reply}")
    text = hso.get("additionalContext")
    check(isinstance(text, str) and bool(text.strip()), f"{label} additionalContext 为空：{reply}")
    return text


def scenario_edit_todo_quiet_stop_no_repeat(
    builtin: HostSide, external: HostSide, git_mode: str,
) -> dict:
    sc = "edit_path_todo_quiet_unrelated_stop_no_repeat"
    pair = ParityPair(sc, git_mode, builtin, external)

    s1 = pair.hook("session_start_s1", "SessionStart", {"session_id": "s1", "source": "startup"})
    _reply_context(s1, "SessionStart", f"{sc}/session_start_s1")
    check(s1["session"] == "s1" and s1["session_ended"] is False, f"{sc} s1 未登记：{s1}")

    up1 = pair.hook("prompt_s1", "UserPromptSubmit", {"session_id": "s1"})
    check(up1["reply"] is None, f"{sc} UserPromptSubmit 应静默：{up1}")

    todo_text = "请核对 src/a.txt 的契约边界"
    pair.tell_todo("tell_todo_a", "todo-a", todo_text, ["src/a.txt"])

    # Unrelated file edit MUST stay quiet and keep todo-a held.
    b_edit = pair.edit("edit_unrelated_b", "s1", "src/b.txt", "beta 1\nbeta 2 unrelated\n")
    check(b_edit["reply"] is None, f"{sc} 无关文件 src/b.txt 必须保持安静：{b_edit}")
    check([h["key"] for h in b_edit["held"]] == ["todo-a"] and b_edit["held"][0]["sent"] is False, f"{sc} 无关编辑后 todo-a 应保留：{b_edit}")

    # Target file edit MUST deliver path-attached todo and clear held.
    a_edit = pair.edit("edit_target_a", "s1", "src/a.txt", "alpha 1\nalpha 2 fixed\n")
    ctx_a = _reply_context(a_edit, "PostToolUse", f"{sc}/edit_target_a")
    check(todo_text in ctx_a and a_edit["held"] == [], f"{sc} Edit src/a.txt 未交付并结清待办：{a_edit}")

    # Stop MUST NOT repeat already-delivered todo and lands both edits identically.
    st1 = pair.hook("stop_s1_no_repeat", "Stop", {"session_id": "s1", "stop_reason": "end_turn", "stop_hook_active": False, "background_tasks": []})
    check(st1["reply"] is None and st1["held"] == [] and st1["idle"] is True, f"{sc} Stop 不得重复已交付待办：{st1}")

    trunk = pair.settle_trunk("trunk_after_s1_stop", "s1", ("src/a.txt", "src/b.txt"))
    check(
        trunk["unlanded"] is False
        and trunk["files"]["src/a.txt"] == "alpha 1\nalpha 2 fixed\n"
        and trunk["files"]["src/b.txt"] == "beta 1\nbeta 2 unrelated\n",
        f"{sc} 主干内容或状态不符：{trunk}",
    )

    # SessionStart(s2) switches session cleanly without resurrecting delivered todo-a.
    s2 = pair.hook("session_start_s2", "SessionStart", {"session_id": "s2", "source": "startup"})
    _reply_context(s2, "SessionStart", f"{sc}/session_start_s2")
    check(s2["session"] == "s2" and s2["held"] == [] and s2["idle"] is False, f"{sc} 换会话后已完成待办不得复活：{s2}")

    st2 = pair.hook("stop_s2_quiet", "Stop", {"session_id": "s2", "stop_reason": "end_turn", "stop_hook_active": False, "background_tasks": []})
    check(st2["reply"] is None and st2["held"] == [], f"{sc} 新会话无待办时 Stop 应安静：{st2}")
    end2 = pair.hook("session_end_s2", "SessionEnd", {"session_id": "s2"})
    check(end2["reply"] is None and end2["session_ended"] is True, f"{sc} SessionEnd 应结束会话：{end2}")
    return pair.summary()


def scenario_session_switch_undelivered_and_stop_once(
    builtin: HostSide, external: HostSide, git_mode: str,
) -> dict:
    sc = "session_switch_undelivered_todo_and_stop_once"
    pair = ParityPair(sc, git_mode, builtin, external)

    s1 = pair.hook("session_start_s1", "SessionStart", {"session_id": "s1", "source": "startup"})
    _reply_context(s1, "SessionStart", f"{sc}/session_start_s1")
    pre_b = pair.hook("pre_bash_s1", "PreToolUse", {"session_id": "s1", "tool_name": "Bash", "tool_use_id": "tu-b1", "tool_input": {"command": "echo check"}})
    check(pre_b["reply"] is None and pre_b["holds"] == 1, f"{sc} Bash PreToolUse 应建立 1 个占位：{pre_b}")

    path_text = "跨会话保留的 src/a.txt 路径待办"
    turn_text = "跨会话保留的收尾待办"
    pair.tell_todo("tell_todo_path", "todo-path", path_text, ["src/a.txt"])
    pair.tell_todo("tell_todo_turn", "todo-turn", turn_text)

    # Unrelated Edit (absolute file_path) + StopFailure in s1 stay silent and retain both todos.
    u1 = pair.edit("edit_unrelated_b_s1", "s1", "src/b.txt", "beta 1\nbeta s1 draft\n", abs_path=True)
    check(u1["reply"] is None and [h["key"] for h in u1["held"]] == ["todo-path", "todo-turn"], f"{sc} s1 无关编辑应安静保留待办：{u1}")
    sf1 = pair.hook("stop_failure_s1", "StopFailure", {"session_id": "s1", "stop_reason": "rate_limit"})
    check(sf1["reply"] is None and [h["key"] for h in sf1["held"]] == ["todo-path", "todo-turn"], f"{sc} StopFailure 应保留待办：{sf1}")

    # SessionStart(s2) switches session, drains s1 hold, reminds once, preserves unfinished todos.
    s2 = pair.hook("session_start_s2", "SessionStart", {"session_id": "s2", "source": "clear"})
    _reply_context(s2, "SessionStart", f"{sc}/session_start_s2")
    check(s2["session"] == "s2" and s2["holds"] == 0, f"{sc} 换会话应切换会话并释放旧占位：{s2}")
    check([h["key"] for h in s2["held"]] == ["todo-path", "todo-turn"] and all(h["sent"] is False for h in s2["held"]), f"{sc} 未完成待办应在新会话保持待交付：{s2}")

    s2_dup = pair.hook("session_start_s2_dup", "SessionStart", {"session_id": "s2", "source": "resume"})
    check(s2_dup["reply"] is None and [h["key"] for h in s2_dup["held"]] == ["todo-path", "todo-turn"], f"{sc} 同会话重复 SessionStart 不应重复开场提醒：{s2_dup}")

    # In s2: unrelated Edit stays silent; target Edit triggers ONLY path-attached todo.
    u2 = pair.edit("edit_unrelated_b_s2", "s2", "src/b.txt", "beta 1\nbeta s2 clean\n", abs_path=True)
    check(u2["reply"] is None and [h["key"] for h in u2["held"]] == ["todo-path", "todo-turn"], f"{sc} s2 无关编辑应保持安静：{u2}")

    a2 = pair.edit("edit_target_a_s2", "s2", "src/a.txt", "alpha 1\nalpha s2 done\n", abs_path=True)
    ctx_a2 = _reply_context(a2, "PostToolUse", f"{sc}/edit_target_a_s2")
    check(path_text in ctx_a2 and turn_text not in ctx_a2, f"{sc} s2 Edit src/a.txt 仅应交付路径待办：{ctx_a2!r}")
    check([h["key"] for h in a2["held"]] == ["todo-turn"], f"{sc} Edit 后应仅余 todo-turn：{a2}")

    # First Stop(s2) delivers ONLY todo-turn; second Stop(s2) does NOT repeat and lands cleanly.
    st_first = pair.hook("stop_s2_first", "Stop", {"session_id": "s2", "stop_reason": "end_turn", "stop_hook_active": False, "background_tasks": []})
    reply1 = st_first["reply"]
    check(
        isinstance(reply1, dict) and reply1.get("decision") == "block"
        and turn_text in reply1.get("reason", "") and path_text not in reply1.get("reason", ""),
        f"{sc} 首次 Stop 仅应交付未交付的 todo-turn：{reply1}",
    )
    check(st_first["held"] == [], f"{sc} 首次 Stop 确认后 held 应清空：{st_first}")

    st_second = pair.hook("stop_s2_second_no_repeat", "Stop", {"session_id": "s2", "stop_reason": "end_turn", "stop_hook_active": True, "background_tasks": []})
    check(st_second["reply"] is None and st_second["held"] == [] and st_second["idle"] is True, f"{sc} 二次 Stop 不得重复已交付待办：{st_second}")

    trunk = pair.settle_trunk("trunk_after_s2_stop", "s2", ("src/a.txt", "src/b.txt"))
    check(
        trunk["unlanded"] is False
        and trunk["files"]["src/a.txt"] == "alpha 1\nalpha s2 done\n"
        and trunk["files"]["src/b.txt"] == "beta 1\nbeta s2 clean\n",
        f"{sc} 主干内容或状态不符：{trunk}",
    )

    end2 = pair.hook("session_end_s2", "SessionEnd", {"session_id": "s2"})
    check(end2["reply"] is None and end2["session_ended"] is True, f"{sc} SessionEnd 应结束会话：{end2}")
    return pair.summary()


SCENARIOS = (
    ("s1", scenario_edit_todo_quiet_stop_no_repeat),
    ("s2", scenario_session_switch_undelivered_and_stop_once),
)


def run_mode(bin_dir: Path, adapter: Path, root: Path, git_mode: str, lineage: bool = False) -> list[dict]:
    mode_dir = root / f"mode-{git_mode}"
    home = mode_dir / "home"
    home.mkdir(parents=True)
    env = env_for_git_mode(bin_dir, mode_dir, home, git_mode)
    results = []
    for tag, fn in SCENARIOS:
        sc_dir = mode_dir / tag
        builtin = HostSide("claude", bin_dir, sc_dir / "builtin", env, adapter=None)
        external = HostSide("claude-code", bin_dir, sc_dir / "external", env, adapter=adapter)
        results.append(fn(builtin, external, git_mode))
    if lineage:
        side = HostSide("claude-code", bin_dir, mode_dir / "lineage", env, adapter)
        step_lineage_on_demand_replay(bin_dir, adapter, mode_dir, side.wt, env)
    return results


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Built-in `claude` vs standalone `claude-code` parity replay")
    ap.add_argument("--bin-dir", required=True, help="Directory with prebuilt aigit and aigit-agent")
    ap.add_argument("--lineage", action="store_true", help="Also replay the standalone adapter's three-level handoffs and missing evidence")
    ap.add_argument(
        "--adapter",
        help="Path to standalone adapter executable to test as `claude-code` (default: copy Python sample bundle)",
    )
    ap.add_argument("--git-mode", choices=("auto", "lib", "no-lib", "both"), default="auto", help="Git backend mode(s) to run")
    ap.add_argument("--json", action="store_true", help="Emit JSON summary")
    ap.add_argument("--keep-temp", action="store_true", help="Keep isolated temporary directory")
    args = ap.parse_args(argv)

    root: Path | None = None
    try:
        bin_dir = Path(args.bin_dir).resolve()
        for name in REQUIRED_BINS:
            exe = _bin_exe(bin_dir, name)
            check(exe.is_file() and os.access(exe, os.X_OK), f"缺少可执行文件：{exe}")

        modes = resolve_git_modes(args.git_mode)
        custom_adapter = resolve_adapter(args.adapter) if args.adapter is not None else None
        root = Path(tempfile.mkdtemp(prefix="aigit-claude-parity-"))
        adapter = custom_adapter if custom_adapter is not None else copy_runtime_bundle(BUNDLE_DIR, root / "plugin")
        runs = {mode: run_mode(bin_dir, adapter, root, mode, args.lineage) for mode in modes}
        summary = {
            "ok": True,
            "hosts": ["claude", "claude-code"],
            "bin_dir": str(bin_dir),
            "adapter": str(adapter),
            "lineage": args.lineage,
            "git_modes": list(modes),
            "runs": runs,
        }
        if args.json:
            print(json.dumps(summary, ensure_ascii=False))
        else:
            names = [r["scenario"] for r in runs[modes[0]]]
            if args.lineage:
                names.append("standalone_lineage")
            print(f"claude-host parity OK ({', '.join(modes)}): {', '.join(names)}")
        return 0
    except SmokeError as err:
        if args.json:
            print(json.dumps({"ok": False, "error": str(err)}, ensure_ascii=False))
        else:
            sys.stderr.write(f"claude-host parity FAILED: {err}\n")
        return 1
    finally:
        if root is not None and not args.keep_temp:
            shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
