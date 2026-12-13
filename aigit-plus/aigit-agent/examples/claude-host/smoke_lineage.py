"""End-to-end on-demand `lineage` lookup replay for `claude-host/smoke.py`.

Exercises the real `aigit-agent-claude-code` bundle against prebuilt `aigit` and
`aigit-agent` binaries using an isolated simulated local Claude Code session and
sidecar directory (`<session_id>.jsonl` + `<session_id>/subagents/agent-<id>.meta.json`).

Verifies end-to-end:
  1. Positive lineage (`parent`, `parent_is_root`, 3-level chain, `PreToolUse` hold
     first-hook resolution, and `PreToolUse` `Read` 0-proc short-circuit):
     - Path-attached todo delivery (`PostToolUse` context + ack): proven parent hears
       child's todo while unrelated sibling does not.
     - Multi-file common-ancestor ownership (`owner_of`): resolves to `sub-lead` instead
       of main `""`.
     - `SubagentStop` todo handoff (`live_heir`): child and grandchild (skipping ended
       child) hand todos up to `sub-lead`, never to main or unrelated sibling.
  2. Delivery confirmation state (`agent status --json`):
     - Broken stdout pipe on `SubagentStop` causes adapter failure (`written:false`)
       and retains the todo in `held` until a clean `SubagentStop` delivers & clears it.
  3. Negative / no-evidence sidecars never falsely claim `sub-lead`:
     - Missing sidecar (and caching: a valid sidecar added after first hook is not
       re-queried), cross-session transcript mismatch, contradictory metadata, corrupt
       JSON, and POSIX symlink all fall back to main `""`, stay invisible to `sub-lead`,
       survive `StopFailure`, and deliver/clear only on main `Stop`.
"""

import json
import os
import stat
import subprocess
from pathlib import Path

from smoke_support import call_hook, check, held_info, run_json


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


def _assert_held_owner(held: dict[str, dict], key: str, owner: str, label: str) -> None:
    item = held.get(key)
    check(item is not None, f"{label}：待办 {key} 应在 held 中，实际={list(held)}")
    check(item.get("todo") is True, f"{label}：{key} 应为 todo：{item}")
    check(item.get("owner") == owner, f"{label}：{key} owner 应为 {owner!r}，实际={item.get('owner')!r}")
    check(item.get("sent") is False, f"{label}：{key} 不应停留在 sent=true：{item}")


def _tell_todo(bin_dir: Path, wt: Path, env: dict, key: str, paths: list[str], text: str) -> None:
    args = [str(bin_dir / "aigit"), "-C", str(wt), "agent", "tell", "--key", key, "--todo"]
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

    # 1. Path-attached todo delivery: unrelated sibling does not hear; proven parent hears & clears.
    _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_lead.txt", "lead v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_child.txt", "child v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-sib", "src/lin_sib.txt", "sib v1\n")
    _tell_todo(bin_dir, wt, env, "lin-hear-child", ["src/lin_child.txt"], "修好 child 路径待办")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-hear-child", "sub-child", "初始归属")

    r_sib = _sub_edit(adapter, wt, env, sid, tp, "sub-sib", "src/lin_child.txt", "sib touch\n")
    check(r_sib.stdout == "", f"无关兄弟不应听到 sub-child 待办：{r_sib.stdout!r}")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-hear-child", "sub-child", "兄弟触碰后")

    r_lead = _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_child.txt", "lead fix\n")
    lead_ctx = _parse_json_reply(r_lead.stdout, "sub-lead 路径待办回复").get("hookSpecificOutput", {})
    check(
        lead_ctx.get("hookEventName") == "PostToolUse"
        and "修好 child 路径待办" in lead_ctx.get("additionalContext", ""),
        f"经 lineage 确认的上级 sub-lead 应收到 child 待办：{r_lead.stdout!r}",
    )
    check("SECRET_" not in r_lead.stdout, f"sidecar 原始字段不得泄漏：{r_lead.stdout!r}")
    check("lin-hear-child" not in _held_by_key(bin_dir, wt, env), "sub-lead 确认回执后 lin-hear-child 应结清")

    # 2. Multi-file LCA ownership (`owner_of`): sub-lead + sub-child -> sub-lead (not main "").
    _sub_edit(adapter, wt, env, sid, tp, "sub-lead", "src/lin_lca_lead.txt", "lca lead\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_lca_child.txt", "lca child\n")
    _tell_todo(bin_dir, wt, env, "lin-lca", ["src/lin_lca_lead.txt", "src/lin_lca_child.txt"], "共同上级待办")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-lca", "sub-lead", "多文件 LCA 归属")
    r_lca = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    lca_j = _parse_json_reply(r_lca.stdout, "sub-lead LCA 待办回复")
    check(lca_j.get("decision") == "block" and "共同上级待办" in lca_j.get("reason", ""), f"sub-lead 应收到 LCA 待办：{r_lca.stdout!r}")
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
    _tell_todo(bin_dir, wt, env, "lin-pre", ["src/lin_pre.txt"], "PreToolUse 缓存血缘交接")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-pre", continued=True).stdout == "", "sub-pre 续行停止应静默交接")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-pre", "sub-lead", "PreToolUse 解析后交接")

    # 4. 3-level handoff (sub-child ends -> sub-lead; sub-grand skips ended sub-child -> sub-lead).
    _sub_edit(adapter, wt, env, sid, tp, "sub-child", "src/lin_handoff.txt", "handoff v1\n")
    _sub_edit(adapter, wt, env, sid, tp, "sub-grand", "src/lin_grand.txt", "grand v1\n")
    _tell_todo(bin_dir, wt, env, "lin-handoff", ["src/lin_handoff.txt"], "child 交接待办")
    _tell_todo(bin_dir, wt, env, "lin-grand", ["src/lin_grand.txt"], "grand 跨代交接待办")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-child", continued=True).stdout == "", "sub-child 续行停止应交接")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-handoff", "sub-lead", "child 交接给上级")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-grand", continued=True).stdout == "", "sub-grand 续行停止应跨代交接")
    _assert_held_owner(_held_by_key(bin_dir, wt, env), "lin-grand", "sub-lead", "grand 跳过已结束中间上级")
    check(_sub_stop(adapter, wt, env, sid, tp, "sub-sib", continued=False).stdout == "", "无关兄弟 SubagentStop 不应拿走上级待办")

    # 5. Broken stdout pipe -> written:false -> todos retained -> clean SubagentStop delivers & clears.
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
        for key in ("lin-pre", "lin-handoff", "lin-grand"):
            _assert_held_owner(after_broken, key, "sub-lead", "断管未确认后保留")

    r_deliv = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    deliv_j = _parse_json_reply(r_deliv.stdout, "sub-lead 交接待办回复")
    reason = deliv_j.get("reason", "")
    check(
        deliv_j.get("decision") == "block"
        and "PreToolUse 缓存血缘交接" in reason
        and "child 交接待办" in reason
        and "grand 跨代交接待办" in reason,
        f"sub-lead SubagentStop 应一并收到交接待办：{r_deliv.stdout!r}",
    )
    after_ok = _held_by_key(bin_dir, wt, env)
    for key in ("lin-pre", "lin-handoff", "lin-grand"):
        check(key not in after_ok, f"sub-lead 确认后 {key} 应结清：{after_ok}")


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

        _tell_todo(bin_dir, wt, env, key, [rel], text)
        _assert_held_owner(_held_by_key(bin_dir, wt, env), key, agent_id, f"{agent_id} 初始归属")

        # sub-lead touching the file MUST NOT hear any unverified/error subagent's todo.
        r_lead = _sub_edit(adapter, wt, env, sid, tp, "sub-lead", rel, f"lead touch {agent_id}\n")
        check(r_lead.stdout == "", f"{agent_id} 无有效血缘证据，sub-lead 不得冒认并听见待办：{r_lead.stdout!r}")

        # Ending the subagent MUST hand its todo to MAIN (""), NEVER to sub-lead.
        check(_sub_stop(adapter, wt, env, sid, case_tp, agent_id, continued=True).stdout == "", f"{agent_id} 续行停止应静默交接")
        _assert_held_owner(_held_by_key(bin_dir, wt, env), key, "", f"{agent_id} 交接归属应回退主会话")

    # sub-lead SubagentStop must receive NONE of these main-owned todos.
    r_lead_stop = _sub_stop(adapter, wt, env, sid, tp, "sub-lead", continued=False)
    check(r_lead_stop.stdout == "", f"sub-lead 结束不应收到主会话待办：{r_lead_stop.stdout!r}")

    # StopFailure retains all main-owned todos; clean main Stop delivers & clears them all.
    r_sf = call_hook(
        adapter, "StopFailure",
        {"hook_event_name": "StopFailure", "session_id": sid, "transcript_path": tp, "cwd": str(wt), "stop_reason": "rate_limit"},
        wt, env,
    )
    check(r_sf.stdout == "", f"StopFailure 不应续行：{r_sf.stdout!r}")
    held_before_stop = _held_by_key(bin_dir, wt, env)
    for _, _, _, key, _ in cases:
        _assert_held_owner(held_before_stop, key, "", "StopFailure 后保留主会话待办")

    r_stop = call_hook(
        adapter, "Stop",
        {
            "hook_event_name": "Stop", "session_id": sid, "transcript_path": tp,
            "cwd": str(wt), "stop_reason": "end_turn", "background_tasks": [],
        },
        wt, env,
    )
    stop_j = _parse_json_reply(r_stop.stdout, "主会话 Stop 回退待办回复")
    stop_reason = stop_j.get("reason", "")
    check(stop_j.get("decision") == "block", f"主会话 Stop 应收到回退待办：{r_stop.stdout!r}")
    for _, _, _, _, text in cases:
        check(text in stop_reason, f"主会话 Stop 缺少回退待办 {text!r}：{stop_j}")
    check(not _held_by_key(bin_dir, wt, env), f"主会话 Stop 确认后 held 应清空：{_held_by_key(bin_dir, wt, env)}")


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
