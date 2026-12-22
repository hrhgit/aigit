"""End-to-end on-demand `lineage` lookup replay for `claude-host/smoke.py`.

Exercises the real `aigit-agent-claude-code` bundle against prebuilt `aigit` and
`aigit-agent` binaries using an isolated simulated local Claude Code session and
sidecar directory (`<session_id>.jsonl` + `<session_id>/subagents/agent-<id>.meta.json`).

Verifies end-to-end:
  1. Positive lineage (`parent`, `parent_is_root`, 3-level chain, `PreToolUse` hold
     first-hook resolution, and `PreToolUse` `Read` 0-proc short-circuit):
     - Explicit `--to` todo delivery (`PostToolUse` context + ack): even with proven
       parent lineage, neither parent nor unrelated sibling receives `sub-child`'s
       todo; hitting any file in a multi-file todo delivers once to `sub-child`.
     - Direct `session.agents` verification: confirms exact `parent` and
       `lineage_unknown` facts for `sub-lead`, `sub-sib`, `sub-child`, `sub-grand`,
       `sub-pre`, and all negative sidecars without inferring lineage from routing.
     - `SubagentStop` address retention: stopped children retain their explicit
       `to` addresses (never reassigned to `sub-lead` or main `""`); original
       addresses still receive their own todos once when resumed/stopped cleanly.
  2. Delivery confirmation state (`agent status --json`):
     - Broken stdout pipe on `SubagentStop` causes adapter failure (`written:false`)
       and retains the todo in `held` until a clean `SubagentStop` delivers & clears it.
  3. Negative / no-evidence sidecars never falsely claim `sub-lead`:
     - Missing sidecar (and caching: a valid sidecar added after first hook is not
       re-queried), cross-session transcript mismatch, contradictory metadata, corrupt
       JSON, and POSIX symlink all record `parent: ""` + `lineage_unknown: true`,
       stay invisible to `sub-lead` and main `Stop`, survive `StopFailure`, and
       deliver/clear only to their explicit original address.
"""

import json
import os
import stat
import subprocess
from pathlib import Path

from smoke_support import call_hook, check, held_info, run, run_json


def _parse_json_reply(stdout: str, label: str) -> dict:
    check(bool(stdout.strip()), f"{label}：期望 JSON 回复，实际为空输出")
    try:
        data = json.loads(stdout)
    except json.JSONDecodeError as err:
        check(False, f"{label}：回复不是有效 JSON（{err}）：{stdout!r}")
    check(isinstance(data, dict), f"{label}：回复顶层不是 JSON 对象：{data!r}")
    return data


def _held_by_key(bin_dir: Path, wt: Path, env: dict) -> dict[str, dict]:
    entry, _ = held_info(bin_dir, wt, env)
    return {
        n["key"]: n
        for n in entry.get("held", [])
        if isinstance(n, dict) and isinstance(n.get("key"), str)
    }


def _read_session_agents(wt: Path, env: dict) -> dict[str, dict]:
    common = run(["git", "-C", str(wt), "rev-parse", "--path-format=absolute", "--git-common-dir"], wt, env).stdout.strip()
    dirs_path = Path(common) / "aigit" / "agent" / "dirs"
    wt_real = os.path.realpath(wt)
    if dirs_path.is_dir():
        for path in dirs_path.glob("*.json"):
            if path.name.endswith(".seen.json"):
                continue
            data = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(data, dict) and os.path.realpath(data.get("dir", "")) == wt_real:
                agents = (data.get("session") or {}).get("agents")
                return agents if isinstance(agents, dict) else {}
    check(False, f"未找到 {wt} 对应的 agent 状态文件：{dirs_path}")
    return {}


def _assert_lineage_entry(agents: dict[str, dict], agent_id: str, parent: str, *, unknown: bool = False) -> None:
    entry = agents.get(agent_id)
    check(isinstance(entry, dict), f"session.agents 缺少 {agent_id!r}：{list(agents)}")
    check(entry.get("parent") == parent, f"{agent_id} parent 应为 {parent!r}，实际={entry!r}")
    actual_unknown = bool(entry.get("lineage_unknown", False))
    check(actual_unknown is unknown, f"{agent_id} lineage_unknown 应为 {unknown!r}，实际={entry!r}")


def _assert_held_to(held: dict[str, dict], key: str, ids: list[str], label: str) -> None:
    item = held.get(key)
    check(item is not None, f"{label}：待办 {key} 应在 held 中，实际={list(held)}")
    check(item.get("todo") is True, f"{label}：{key} 应为 todo：{item}")
    expected_to = {"mode": "ids", "ids": ids}
    check(item.get("to") == expected_to, f"{label}：{key} to 应为 {expected_to!r}，实际={item.get('to')!r}")
    check("owner" not in item, f"{label}：{key} 不应再包含旧 owner 字段：{item}")
    check(item.get("sent") is False, f"{label}：{key} 不应停留在 sent=true：{item}")


def _tell_todo(bin_dir: Path, wt: Path, env: dict, key: str, paths: list[str], text: str, to: list[str]) -> None:
    args = [str(bin_dir / "aigit"), "-C", str(wt), "agent", "tell", "--key", key, "--todo"]
    for recipient in to:
        args.extend(["--to", recipient])
    for p in paths:
        args.extend(["--path", p])
    args.extend(["--text", text])
    res = run_json(args, wt, env)
    check(res.get("ok") is True, f"agent tell {key} 失败：{res}")


def _write_meta(transcripts: Path, sid: str, agent_id: str, data: dict | str | bytes) -> Path:
    sub_dir = transcripts / sid / "subagents"
    sub_dir.mkdir(parents=True, exist_ok=True)
    path = sub_dir / f"agent-{agent_id}.meta.json"
    if isinstance(data, bytes):
        path.write_bytes(data)
    elif isinstance(data, str):
        path.write_text(data, encoding="utf-8")
    else:
        path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    return path


def _sub_edit(adapter: Path, wt: Path, env: dict, sid: str, tp: str, agent_id: str, rel: str, body: str):
    target = wt / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(body, encoding="utf-8")
    return call_hook(
        adapter, "PostToolUse",
        {
            "hook_event_name": "PostToolUse",
            "session_id": sid,
            "transcript_path": tp,
            "cwd": str(wt),
            "agent_id": agent_id,
            "agent_type": "worker",
            "tool_name": "Edit",
            "tool_input": {"file_path": rel},
            "tool_response": {"filePath": rel},
        },
        wt, env,
    )


def _sub_stop(adapter: Path, wt: Path, env: dict, sid: str, tp: str, agent_id: str, continued: bool = False):
    return call_hook(
        adapter, "SubagentStop",
        {
            "hook_event_name": "SubagentStop",
            "session_id": sid,
            "transcript_path": tp,
            "cwd": str(wt),
            "agent_id": agent_id,
            "agent_type": "worker",
            "stop_hook_active": continued,
            "background_tasks": [],
        },
        wt, env,
    )


def _call_hook_broken_stdout(adapter: Path, hook: str, payload: dict, wt: Path, env: dict) -> tuple[int, str]:
    r_fd, w_fd = os.pipe()
    os.close(r_fd)
    try:
        proc = subprocess.run(
            [str(adapter), "hook", hook], input=json.dumps(payload),
            cwd=str(wt), env=env, stdout=w_fd, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", timeout=30,
        )
    finally:
        os.close(w_fd)
    return proc.returncode, proc.stderr


def _replay_positive_hear_and_lca(
    bin_dir: Path, adapter: Path, wt: Path, env: dict, transcripts: Path, sid: str, tp: str,
) -> Path:
    _write_meta(transcripts, sid, "sub-lead", {"parentAgentId": "", "spawnDepth": 1, "prompt": "SECRET_LEAD"})
    _write_meta(transcripts, sid, "sub-sib", {"parentAgentId": "", "spawnDepth": 1})
    _write_meta(transcripts, sid, "sub-child", {"parentAgentId": "sub-lead", "spawnDepth": 2, "prompt": "SECRET_CHILD"})
    _write_meta(transcripts, sid, "sub-grand", {"parentAgentId": "sub-child", "spawnDepth": 3})
    pre_meta = _write_meta(transcripts, sid, "sub-pre", {"parentAgentId": "sub-lead", "spawnDepth": 2})

    # 1. Explicit `--to sub-child` multi-file todo: neither sibling nor proven parent receives it;
    #    sub-child receives once on first file hit and a second file does not repeat it.
    _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_lead.txt", "lead v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_child.txt", "child v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-sib", "src/lin_sib.txt", "sib v1\n")
    agents = _read_session_agents(wt, env)
    _assert_lineage_entry(agents, "sub-lead", "")
    _assert_lineage_entry(agents, "sub-sib", "")
    _assert_lineage_entry(agents, "sub-child", "sub-lead")

    _tell_todo(
        bin_dir, wt, env, "lin-hear-child",
        ["src/lin_child.txt", "src/lin_child_b.txt"],
        "修好 child 路径待办", ["sub-child"],
    )
    _assert_held_to(_held_by_key(bin_dir, wt, env), "lin-hear-child", ["sub-child"], "初始收件地址")

    r_sib = _sub_edit(adapter, wt, env, sid, tp, "sub-sib", "src/lin_child.txt", "sib touch\n")
    check(r_sib.stdout == "", f"无关兄弟不应收到 sub-child 待办：{r_sib.stdout!r}")
    r_lead = _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_child.txt", "lead fix\n")
    check(r_lead.stdout == "", f"即使有父子关系，上级 sub-lead 也不应收到 sub-child 待办：{r_lead.stdout!r}")
    _assert_held_to(_held_by_key(bin_dir, wt, env), "lin-hear-child", ["sub-child"], "兄弟与上级触碰后")

    r_child = _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_child.txt", "child fix\n")
    child_ctx = _parse_json_reply(r_child.stdout, "sub-child 路径待办回复").get("hookSpecificOutput", {})
    check(
        child_ctx.get("hookEventName") == "PostToolUse"
        and "修好 child 路径待办" in child_ctx.get("additionalContext", ""),
        f"原收件地址 sub-child 应收到待办：{r_child.stdout!r}",
    )
    check("SECRET_" not in r_child.stdout, f"sidecar 原始字段不得泄漏：{r_child.stdout!r}")
    check("lin-hear-child" not in _held_by_key(bin_dir, wt, env), "sub-child 确认回执后 lin-hear-child 应结清")
    r_child_b = _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_child_b.txt", "child second\n")
    check(r_child_b.stdout == "", f"多文件命中一次后不应重复：{r_child_b.stdout!r}")

    # 2. Explicit `--to sub-lead` multi-file todo stays with sub-lead and settles on sub-lead stop.
    _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_lca_lead.txt", "lca lead\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_lca_child.txt", "lca child\n")
    _tell_todo(
        bin_dir, wt, env, "lin-lca",
        ["src/lin_lca_lead.txt", "src/lin_lca_child.txt"],
        "明确发给 sub-lead 待办", ["sub-lead"],
    )
    _assert_held_to(_held_by_key(bin_dir, wt, env), "lin-lca", ["sub-lead"], "多文件显式地址")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-child", continued=False).stdout == "", "sub-child 结束不应拿走 sub-lead 待办")
    r_lca = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    lca_j = _parse_json_reply(r_lca.stdout, "sub-lead 待办回复")
    check(lca_j.get("decision") == "block" and "明确发给 sub-lead 待办" in lca_j.get("reason", ""), f"sub-lead 应收到自己待办：{r_lca.stdout!r}")
    check("lin-lca" not in _held_by_key(bin_dir, wt, env), "lin-lca 确认后应结清")
    return pre_meta


def _replay_positive_pretool_and_handoff(
    bin_dir: Path, adapter: Path, root: Path, wt: Path, env: dict, sid: str, tp: str, pre_meta: Path,
) -> None:
    # 3. PreToolUse Read short-circuits (0 proc); PreToolUse Bash resolves lineage before sidecar deletion.
    if os.name == "posix":
        trap = root / "trap-lineage-agent"
        trap.write_text("#!/bin/sh\nexit 97\n", encoding="utf-8")
        trap.chmod(trap.stat().st_mode | stat.S_IXUSR)
        r_sc = call_hook(
            adapter, "PreToolUse",
            {
                "hook_event_name": "PreToolUse", "session_id": sid, "transcript_path": tp,
                "cwd": str(wt), "agent_id": "sub-grand", "agent_type": "worker",
                "tool_name": "Read", "tool_input": {"file_path": "src/lin_child.txt"},
            },
            wt, dict(env, AIGIT_AGENT_BIN=str(trap)),
        )
        check(r_sc.stdout == "", f"子任务普通 PreToolUse 应短路：{r_sc.stdout!r}")

    call_hook(
        adapter, "PreToolUse",
        {
            "hook_event_name": "PreToolUse", "session_id": sid, "transcript_path": tp,
            "cwd": str(wt), "agent_id": "sub-pre", "agent_type": "worker",
            "tool_name": "Bash", "tool_use_id": "tu-pre-lin", "tool_input": {"command": "true"},
        },
        wt, env,
    )
    pre_meta.unlink()  # Delete sidecar before PostToolUse to prove PreToolUse cached lineage.
    call_hook(
        adapter, "PostToolUse",
        {
            "hook_event_name": "PostToolUse", "session_id": sid, "transcript_path": tp,
            "cwd": str(wt), "agent_id": "sub-pre", "agent_type": "worker",
            "tool_name": "Bash", "tool_use_id": "tu-pre-lin", "tool_input": {"command": "true"},
            "tool_response": {"stdout": "", "interrupted": False},
        },
        wt, env,
    )
    _sub_edit(adapter, wt, env, sid, tp, "sub-pre", "src/lin_pre.txt", "pre work\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_handoff.txt", "handoff v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-grand", "src/lin_grand.txt", "grand v1\n")
    agents = _read_session_agents(wt, env)
    _assert_lineage_entry(agents, "sub-pre", "sub-lead")
    _assert_lineage_entry(agents, "sub-grand", "sub-child")

    _tell_todo(bin_dir, wt, env, "lin-pre", ["src/lin_pre.txt"], "PreToolUse 缓存血缘保留地址", ["sub-pre"])
    _tell_todo(bin_dir, wt, env, "lin-handoff", ["src/lin_handoff.txt"], "child 保留原地址待办", ["sub-child"])
    _tell_todo(bin_dir, wt, env, "lin-grand", ["src/lin_grand.txt"], "grand 保留原地址待办", ["sub-grand"])
    _tell_todo(bin_dir, wt, env, "lin-lead-stop", ["src/lin_lead.txt"], "sub-lead 断管重送待办", ["sub-lead"])

    # 4. Stopped children keep their explicit `to` addresses; parent/sibling never receive them.
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-pre", continued=True).stdout == "", "sub-pre 续行停止应保留地址")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-child", continued=True).stdout == "", "sub-child 续行停止应保留地址")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-grand", continued=True).stdout == "", "sub-grand 续行停止应保留地址")
    after_stop = _held_by_key(bin_dir, wt, env)
    _assert_held_to(after_stop, "lin-pre", ["sub-pre"], "sub-pre 停止后仍留原地址")
    _assert_held_to(after_stop, "lin-handoff", ["sub-child"], "sub-child 停止后仍留原地址")
    _assert_held_to(after_stop, "lin-grand", ["sub-grand"], "sub-grand 停止后仍留原地址")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-sib", continued=False).stdout == "", "无关兄弟 SubagentStop 不应拿走待办")

    # 5. Broken stdout pipe -> written:false -> todo retained -> clean SubagentStop delivers only own todo.
    if os.name == "posix":
        rc, err_txt = _call_hook_broken_stdout(
            adapter, "SubagentStop",
            {
                "hook_event_name": "SubagentStop", "session_id": sid, "transcript_path": tp,
                "cwd": str(wt), "agent_id": "sub-lead", "agent_type": "worker",
                "stop_hook_active": False, "background_tasks": [],
            },
            wt, env,
        )
        check(rc != 0 and bool(err_txt.strip()), f"stdout 断管必须失败拒绝确认：rc={rc}, stderr={err_txt!r}")
        after_broken = _held_by_key(bin_dir, wt, env)
        _assert_held_to(after_broken, "lin-lead-stop", ["sub-lead"], "断管未确认后保留")
        _assert_held_to(after_broken, "lin-pre", ["sub-pre"], "断管后不串地址")
        _assert_held_to(after_broken, "lin-handoff", ["sub-child"], "断管后不串地址")
        _assert_held_to(after_broken, "lin-grand", ["sub-grand"], "断管后不串地址")

    r_deliv = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    deliv_j = _parse_json_reply(r_deliv.stdout, "sub-lead 待办回复")
    reason = deliv_j.get("reason", "")
    check(
        deliv_j.get("decision") == "block"
        and "sub-lead 断管重送待办" in reason
        and "PreToolUse 缓存血缘保留地址" not in reason
        and "child 保留原地址待办" not in reason
        and "grand 保留原地址待办" not in reason,
        f"sub-lead SubagentStop 应只收到自己待办：{r_deliv.stdout!r}",
    )
    after_lead = _held_by_key(bin_dir, wt, env)
    check("lin-lead-stop" not in after_lead, f"sub-lead 确认后 lin-lead-stop 应结清：{after_lead}")

    # Original ended addresses still receive their own todos once.
    for agent_id, key, text in (
        ("sub-pre", "lin-pre", "PreToolUse 缓存血缘保留地址"),
        ("sub-child", "lin-handoff", "child 保留原地址待办"),
        ("sub-grand", "lin-grand", "grand 保留原地址待办"),
    ):
        r_own = _sub_stop(adapter, wt, env, sid, tp, agent_id, continued=False)
        own_j = _parse_json_reply(r_own.stdout, f"{agent_id} 原地址重新接收回复")
        check(own_j.get("decision") == "block" and text in own_j.get("reason", ""), f"{agent_id} 应收到原地址待办：{r_own.stdout!r}")
        check(key not in _held_by_key(bin_dir, wt, env), f"{agent_id} 确认后 {key} 应结清")


def _replay_negative_no_false_parent(
    bin_dir: Path, adapter: Path, root: Path, wt: Path, env: dict, transcripts: Path, sid: str, tp: str,
) -> None:
    # Prepare deceptive/invalid sidecars claiming sub-lead (plus missing and corrupt).
    other_sid = "cc-lin-other"
    (transcripts / f"{other_sid}.jsonl").write_text("", encoding="utf-8")
    _write_meta(transcripts, other_sid, "sub-cross", {"parentAgentId": "sub-lead", "spawnDepth": 2})
    _write_meta(transcripts, sid, "sub-contra", {"parentAgentId": "sub-lead", "spawnDepth": 1})
    _write_meta(transcripts, sid, "sub-corrupt", "{bad-json")

    cases: list[tuple[str, str, str, str, str]] = [
        ("sub-missing", tp, "src/lin_unk_miss.txt", "lin-unk-miss", "无 sidecar 待办"),
        ("sub-cross", str(transcripts / f"{other_sid}.jsonl"), "src/lin_unk_cross.txt", "lin-unk-cross", "跨会话 sidecar 待办"),
        ("sub-contra", tp, "src/lin_unk_contra.txt", "lin-unk-contra", "矛盾深度 sidecar 待办"),
        ("sub-corrupt", tp, "src/lin_unk_corrupt.txt", "lin-unk-corrupt", "损坏 JSON sidecar 待办"),
    ]
    if os.name == "posix":
        ext_target = root / "external-lineage.meta.json"
        ext_target.write_text('{"parentAgentId":"sub-lead","spawnDepth":2}', encoding="utf-8")
        sym_path = transcripts / sid / "subagents" / "agent-sub-sym.meta.json"
        os.symlink(str(ext_target), str(sym_path))
        cases.append(("sub-sym", tp, "src/lin_unk_sym.txt", "lin-unk-sym", "软链 sidecar 待办"))

    for agent_id, case_tp, rel, key, text in cases:
        _sub_edit(adapter, wt, env, sid, case_tp, agent_id, rel, f"{agent_id} v1\n")

        # For sub-missing, drop a valid sidecar AFTER first hook and send a 2nd hook before tell
        # to prove aigit-agent cached the first null lookup and never re-queries lineage.
        if agent_id == "sub-missing":
            _write_meta(transcripts, sid, "sub-missing", {"parentAgentId": "sub-lead", "spawnDepth": 2})
            r_retry = call_hook(
                adapter, "PostToolUse",
                {
                    "hook_event_name": "PostToolUse", "session_id": sid, "transcript_path": tp,
                    "cwd": str(wt), "agent_id": "sub-missing", "agent_type": "worker",
                    "tool_name": "Read", "tool_input": {"file_path": rel},
                    "tool_response": {"file": {"startLine": 1, "numLines": 1, "totalLines": 1}},
                },
                wt, env,
            )
            check(r_retry.stdout == "", f"sub-missing 二次 Read 不应产生输出：{r_retry.stdout!r}")

        _assert_lineage_entry(_read_session_agents(wt, env), agent_id, "", unknown=True)

        _tell_todo(bin_dir, wt, env, key, [rel], text, [agent_id])
        _assert_held_to(_held_by_key(bin_dir, wt, env), key, [agent_id], f"{agent_id} 初始收件地址")

        # sub-lead touching the file MUST NOT hear any unverified/error subagent's todo.
        r_lead = _sub_edit(adapter, wt, env, sid, tp, "sub-lead", rel, f"lead touch {agent_id}\n")
        check(r_lead.stdout == "", f"{agent_id} 无有效血缘证据，sub-lead 不得冒认并听见待办：{r_lead.stdout!r}")

        # Ending the subagent MUST retain its explicit address, never reassigning to main or sub-lead.
        check(_sub_stop(adapter, wt, env, sid, case_tp, agent_id, continued=True).stdout == "", f"{agent_id} 续行停止应保留地址")
        _assert_held_to(_held_by_key(bin_dir, wt, env), key, [agent_id], f"{agent_id} 停止后仍留原地址")

    # sub-lead SubagentStop must receive NONE of these subagent-addressed todos.
    r_lead_stop = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    check(r_lead_stop.stdout == "", f"sub-lead 结束不应收到他人待办：{r_lead_stop.stdout!r}")

    # StopFailure and main Stop must NOT take over explicit subagent todos.
    r_sf = call_hook(
        adapter, "StopFailure",
        {"hook_event_name": "StopFailure", "session_id": sid, "transcript_path": tp, "cwd": str(wt), "stop_reason": "rate_limit"},
        wt, env,
    )
    check(r_sf.stdout == "", f"StopFailure 不应续行：{r_sf.stdout!r}")
    held_before_stop = _held_by_key(bin_dir, wt, env)
    for agent_id, _, _, key, _ in cases:
        _assert_held_to(held_before_stop, key, [agent_id], "StopFailure 后保留原地址")

    r_stop = call_hook(
        adapter, "Stop",
        {
            "hook_event_name": "Stop", "session_id": sid, "transcript_path": tp,
            "cwd": str(wt), "stop_reason": "end_turn", "background_tasks": [],
        },
        wt, env,
    )
    check(r_stop.stdout == "", f"主会话 Stop 不应接手子任务显式地址待办：{r_stop.stdout!r}")
    held_after_main = _held_by_key(bin_dir, wt, env)
    for agent_id, _, _, key, _ in cases:
        _assert_held_to(held_after_main, key, [agent_id], "主会话 Stop 后仍留原地址")

    # Each original address still receives its own todo once and clears it.
    for agent_id, case_tp, _, key, text in cases:
        r_own = _sub_stop(adapter, wt, env, sid, case_tp, agent_id, continued=False)
        own_j = _parse_json_reply(r_own.stdout, f"{agent_id} 原地址待办回复")
        check(own_j.get("decision") == "block" and text in own_j.get("reason", ""), f"{agent_id} 应收到原地址待办：{r_own.stdout!r}")
        check(key not in _held_by_key(bin_dir, wt, env), f"{agent_id} 确认后 {key} 应结清")


def step_lineage_on_demand_replay(bin_dir: Path, adapter: Path, root: Path, wt: Path, env: dict) -> None:
    transcripts = root / "claude-sessions"
    transcripts.mkdir(parents=True, exist_ok=True)
    sid = "cc-lin-s1"
    tp = str(transcripts / f"{sid}.jsonl")
    Path(tp).write_text("", encoding="utf-8")

    call_hook(
        adapter, "SessionStart",
        {"hook_event_name": "SessionStart", "session_id": sid, "transcript_path": tp, "cwd": str(wt), "source": "startup"},
        wt, env,
    )
    check(held_info(bin_dir, wt, env)[0].get("session") == sid, "lineage 回放会话未登记")

    pre_meta = _replay_positive_hear_and_lca(bin_dir, adapter, wt, env, transcripts, sid, tp)
    _replay_positive_pretool_and_handoff(bin_dir, adapter, root, wt, env, sid, tp, pre_meta)
    _replay_negative_no_false_parent(bin_dir, adapter, root, wt, env, transcripts, sid, tp)

    call_hook(
        adapter, "SessionEnd",
        {"hook_event_name": "SessionEnd", "session_id": sid, "transcript_path": tp, "cwd": str(wt)},
        wt, env,
    )
