"""Claude Code hook payload translation (9 hooks -> v1) and native reply rendering."""

import os
import sys

from . import HOOK_MOMENTS, HOST_ID, PROTOCOL_VERSION, WAKE_CAPS
from .strict_json import encode_json_line, is_strict_int, read_stdin_json

FOREGROUND_HOLD_TOOLS = frozenset({"Bash", "PowerShell", "MultiEdit", "REPL"})
BACKGROUND_TOOLS = frozenset({"Monitor"})
WHOLE_FILE_WRITE_TOOLS = frozenset({"Write"})
HOLD_OR_GUARD_BEFORE_TOOLS = FOREGROUND_HOLD_TOOLS | BACKGROUND_TOOLS | WHOLE_FILE_WRITE_TOOLS
SHELL_TOOLS = frozenset({"Bash", "PowerShell", "Monitor"})
READ_ONLY_TOOLS = frozenset(
    "Read NotebookRead Glob Grep LS WebFetch WebSearch LSP AskUserQuestion TodoRead TodoWrite "
    "TaskCreate TaskGet TaskList TaskUpdate TaskStop TaskOutput EnterPlanMode ExitPlanMode "
    "ToolSearch WaitForMcpServers ListMcpResourcesTool ReadMcpResourceTool ListAgents "
    "SendMessage CronCreate CronDelete CronList ScheduleWakeup PushNotification "
    "ReportFindings SendFeedback EndConversation ListPlugins ListSkills SearchPlugins "
    "SearchSkills SuggestPluginInstall SuggestSkills propose_skills Artifact SendUserFile "
    "ShareOnboardingGuide SubagentHandback RemoteTrigger".split()
)
BUILTIN_OTHER_TOOLS = frozenset(
    "Edit Write MultiEdit NotebookEdit Agent Task Workflow REPL Skill EnterWorktree ExitWorktree".split()
)
BUILTIN_TOOLS = READ_ONLY_TOOLS | SHELL_TOOLS | BUILTIN_OTHER_TOOLS
FAILED_STOP_REASONS = frozenset({
    "aborted", "error", "blocked", "max-tokens", "max_tokens", "interrupted",
    "forked", "refusal", "rate_limit", "rate-limit", "quota", "quota_exceeded",
    "model_context_window_exceeded",
})
MAX_USIZE = (1 << 63) - 1


def opt_str(obj: dict, key: str) -> tuple[str | None, str | None]:
    val = obj.get(key)
    if val is None:
        return None, None
    if not isinstance(val, str):
        return None, f"{key} 必须是字符串"
    return (val.strip() or None), None


def opt_bool(obj: dict, key: str) -> tuple[bool | None, str | None]:
    val = obj.get(key)
    if val is None:
        return None, None
    return (val, None) if isinstance(val, bool) else (None, f"{key} 必须是布尔值")


def opt_str_fields(obj: dict, keys: tuple[str, ...]) -> tuple[dict[str, str | None], str | None]:
    out: dict[str, str | None] = {}
    for key in keys:
        val, err = opt_str(obj, key)
        if err:
            return {}, err
        out[key] = val
    return out, None


def has_non_empty_value(val) -> bool:
    if val is None or val is False:
        return False
    if isinstance(val, str):
        return bool(val.strip())
    return bool(val) if isinstance(val, (list, dict)) else True


def has_range_arg(obj: dict, keys: tuple[str, ...]) -> bool:
    for key in keys:
        val = obj.get(key)
        if val is None:
            continue
        if isinstance(val, bool) and val:
            return True
        if isinstance(val, (int, float)) and not isinstance(val, bool) and val != 0:
            return True
        if isinstance(val, str) and val.strip():
            return True
        if isinstance(val, (list, dict)) and val:
            return True
    return False


def resolve_hook_name(cli_hook: str | None, payload: dict) -> tuple[str | None, int]:
    cli = cli_hook.strip() if isinstance(cli_hook, str) else None
    if cli_hook is not None and not cli:
        sys.stderr.write(f"{HOST_ID}: hook 参数不能为空\n")
        return None, 2
    raw_body = payload.get("hook_event_name")
    if raw_body is None:
        body = None
    elif not isinstance(raw_body, str) or not raw_body.strip():
        sys.stderr.write(f"{HOST_ID}: hook_event_name 必须是非空字符串\n")
        return None, 1
    else:
        body = raw_body.strip()
    if cli and body and cli != body:
        sys.stderr.write(f"{HOST_ID}: CLI hook {cli!r} 与 hook_event_name {body!r} 不一致\n")
        return None, 2
    name = cli or body
    if not name:
        sys.stderr.write(f"{HOST_ID}: 缺少 hook_event_name 且未传入 hook 参数\n")
        return None, 1
    if name not in HOOK_MOMENTS:
        sys.stderr.write(f"{HOST_ID}: 不支持的未知 hook：{name!r}（仅支持 {', '.join(HOOK_MOMENTS)}）\n")
        return None, 1
    return name, 0


def opt_first_str(obj: dict, keys: tuple[str, ...]) -> tuple[str | None, str | None]:
    for key in keys:
        val, err = opt_str(obj, key)
        if err:
            return None, err
        if val is not None:
            return val, None
    return None, None


def positive_usize(obj: dict, keys: tuple[str, ...]) -> int | None:
    for key in keys:
        val = obj.get(key)
        if is_strict_int(val) and 1 <= val <= MAX_USIZE:
            return val
    return None


def range_from_args(tool_input: dict) -> tuple[int, int] | None:
    vr = tool_input.get("view_range")
    if isinstance(vr, list) and len(vr) == 2:
        s, e = vr
        if is_strict_int(s) and is_strict_int(e) and 1 <= s <= e <= MAX_USIZE:
            return s, e
    s = positive_usize(tool_input, ("StartLine", "start_line"))
    e = positive_usize(tool_input, ("EndLine", "end_line"))
    if s is not None and e is not None and e >= s:
        return s, e
    limit = positive_usize(tool_input, ("limit",))
    if limit is not None:
        start = positive_usize(tool_input, ("offset",)) or 1
        return start, min(start + limit - 1, MAX_USIZE)
    return None


def extract_multi_edit_paths(tool_input: dict) -> tuple[list[str] | None, str | None]:
    fp, err = opt_str(tool_input, "file_path")
    if err:
        return None, err
    paths: list[str] = []
    seen: set[str] = set()

    def push(raw: str | None) -> None:
        if raw and raw not in seen:
            seen.add(raw)
            paths.append(raw)

    push(fp)
    edits = tool_input.get("edits")
    if isinstance(edits, list):
        for item in edits:
            if not isinstance(item, dict):
                continue
            for key in ("file_path", "path"):
                val = item.get(key)
                if isinstance(val, str) and val.strip():
                    push(val.strip())
                    break
    return (paths or None), None


def extract_tool_paths_and_command(name: str, tool_input: dict) -> tuple[list[str] | None, str | None, list[str], str | None, str | None]:
    writes: list[str] | None = None
    read_fp: str | None = None
    looks: list[str] = []
    if name in ("Edit", "Write"):
        fp, err = opt_str(tool_input, "file_path")
        if err:
            return None, None, [], None, err
        writes = [fp] if fp else None
    elif name == "MultiEdit":
        writes, err = extract_multi_edit_paths(tool_input)
        if err:
            return None, None, [], None, err
    elif name == "NotebookEdit":
        nb, err = opt_first_str(tool_input, ("notebook_path", "file_path"))
        if err:
            return None, None, [], None, err
        writes = [nb] if nb else None
    elif name == "Read":
        writes = []
        read_fp, err = opt_str(tool_input, "file_path")
        if err:
            return None, None, [], None, err
        look_path = read_fp
        if look_path is None:
            look_path, err = opt_str(tool_input, "notebook_path")
            if err:
                return None, None, [], None, err
        looks = [look_path] if look_path else []
    elif name == "NotebookRead":
        writes = []
        lp, err = opt_first_str(tool_input, ("file_path", "notebook_path"))
        if err:
            return None, None, [], None, err
        looks = [lp] if lp else []
    elif name in ("Grep", "Glob", "LS"):
        writes = []
        sp, err = opt_str(tool_input, "path")
        if err:
            return None, None, [], None, err
        looks = [sp] if sp else []
    elif name in READ_ONLY_TOOLS:
        writes = []

    cmd: str | None = None
    if name in SHELL_TOOLS:
        cmd, err = opt_str(tool_input, "command")
        if err:
            return None, None, [], None, err
    return writes, read_fp, looks, cmd, None


def classify_claude_read(path: str | None, tool_input: dict, response, succeeded: bool) -> tuple[list[str], list[dict]]:
    if not path or has_range_arg(tool_input, ("pages",)):
        return [], []
    if succeeded and isinstance(response, dict) and isinstance(response.get("file"), dict):
        f = response["file"]
        start, num, total = f.get("startLine"), f.get("numLines"), f.get("totalLines")
        if all(is_strict_int(v) and 0 <= v <= MAX_USIZE for v in (start, num, total)):
            if start == 1 and total > 0 and num >= total:
                return [path], []
            if start >= 1 and num > 0:
                return [], [{"path": path, "start": start, "end": min(start + num - 1, MAX_USIZE)}]
            return [], []
    if not has_range_arg(tool_input, ("offset", "limit", "pages")):
        return [path], []
    rng = range_from_args(tool_input)
    if rng is not None:
        return [], [{"path": path, "start": rng[0], "end": rng[1]}]
    return [], []


def extract_bg_task_id(response) -> str | None:
    if not isinstance(response, dict):
        return None
    val = response.get("backgroundTaskId")
    if isinstance(val, str):
        tid = val.strip()
        if tid and not any(ch in tid for ch in ("\n", "\r", "\0")):
            return tid
    return None


def is_backgrounded(response) -> bool:
    if not isinstance(response, dict):
        return False
    bg_id = response.get("backgroundTaskId")
    has_bg_id = bool(bg_id.strip()) if isinstance(bg_id, str) else (bg_id is not None and bg_id is not False)
    timed_out = response.get("timedOutAfterMs")
    return (
        has_bg_id or response.get("backgroundedByUser") is True
        or (timed_out is not None and timed_out is not False)
        or response.get("status") in ("async_launched", "remote_launched")
    )


def post_tool_ok(name: str, background: bool, response) -> bool | None:
    if background or response is None:
        return None
    if isinstance(response, dict):
        if any(response.get(k) is True for k in ("interrupted", "is_error", "isError")):
            return False
        meta = response.get("metadata") if isinstance(response.get("metadata"), dict) else {}
        code = response.get("exit_code") if is_strict_int(response.get("exit_code")) else (
            meta.get("exit_code") if is_strict_int(meta.get("exit_code")) else None
        )
        if code is not None:
            return code == 0
        if name in ("Bash", "PowerShell"):
            return True if (isinstance(response.get("stdout"), str) and response.get("interrupted") is False) else None
        return True
    return not (isinstance(response, str) and name in BUILTIN_TOOLS)


def parse_tool(payload: dict, phase: str) -> tuple[dict | None, str | None]:
    name, err = opt_str(payload, "tool_name")
    if err or not name:
        return None, err or "缺少有效的 tool_name"
    raw_input = payload.get("tool_input")
    if raw_input is not None and not isinstance(raw_input, dict):
        return None, "tool_input 必须是 JSON 对象"
    tool_input = raw_input or {}
    call_id, err = opt_str(payload, "tool_use_id")
    if err:
        return None, err
    input_bg, err = opt_bool(tool_input, "run_in_background")
    if err:
        return None, err
    writes, read_fp, looks, command, err = extract_tool_paths_and_command(name, tool_input)
    if err:
        return None, err

    response = payload.get("tool_response")
    reads, read_ranges = classify_claude_read(read_fp, tool_input, response, phase == "after_ok") if name == "Read" else ([], [])
    bg_flag = bool(input_bg) or name in BACKGROUND_TOOLS
    task_id: str | None = None
    if phase == "before":
        background, ok = bg_flag, None
    elif phase == "after_fail":
        background, ok = False, False
    elif is_backgrounded(response):
        background, ok = True, None
        task_id = extract_bg_task_id(response)
    else:
        raw_ok = post_tool_ok(name, False, response)
        if raw_ok is False:
            background, ok = False, False
        else:
            background = bg_flag
            ok = None if background else raw_ok

    return {
        "name": name, "id": call_id, "writes": writes,
        "whole_file_writes": list(writes) if (name in WHOLE_FILE_WRITE_TOOLS and writes) else [],
        "reads": reads, "read_ranges": read_ranges, "looks": looks,
        "command": command, "ok": ok, "background": background, "task_id": task_id,
    }, None


def can_short_circuit_pre_tool(tool: dict) -> bool:
    return tool["name"] not in HOLD_OR_GUARD_BEFORE_TOOLS and tool["background"] is False


def parse_turn_end(hook_name: str, payload: dict) -> tuple[dict | None, str | None]:
    continued, err = opt_bool(payload, "stop_hook_active")
    if err:
        return None, err
    raw_bg = payload.get("background_tasks")
    if raw_bg is not None and not isinstance(raw_bg, list):
        return None, "background_tasks 必须是数组"
    raw_reason = payload.get("stop_reason")
    stop_reason = raw_reason.strip().lower() if isinstance(raw_reason, str) and raw_reason.strip() else None
    failed = (
        hook_name == "StopFailure" or has_non_empty_value(payload.get("error"))
        or any(payload.get(k) is True for k in ("is_error", "interrupted", "aborted", "is_interrupt"))
        or (stop_reason is not None and stop_reason in FAILED_STOP_REASONS)
    )
    out: dict = {"outcome": "failed" if failed else "normal", "can_continue": hook_name in ("Stop", "SubagentStop"), "continued": bool(continued)}
    if isinstance(raw_bg, list):
        out["background"] = len(raw_bg) > 0
    return out, None


def build_hook_request(hook_name: str, payload: dict) -> tuple[dict | None, str | None, bool, str | None]:
    fields, err = opt_str_fields(payload, ("session_id", "cwd", "agent_id"))
    if err:
        return None, None, False, err
    session, raw_cwd, agent_id = fields["session_id"], fields["cwd"], fields["agent_id"]
    if session is not None and any(ch in session for ch in ("\n", "\r", "\0")):
        return None, None, False, "session_id 含非法控制字符"
    if raw_cwd is not None and ("\0" in raw_cwd or not os.path.isabs(raw_cwd) or not os.path.isdir(raw_cwd)):
        return None, None, False, f"cwd 必须是存在的绝对目录：{raw_cwd!r}"
    if hook_name == "SubagentStop" and agent_id is None:
        return None, None, False, "SubagentStop 缺少有效的 agent_id"
    agent_type = None
    if agent_id is not None:
        agent_type, err = opt_str(payload, "agent_type")
        if err:
            return None, None, False, err
    workdir = raw_cwd or os.getcwd()

    moment = HOOK_MOMENTS[hook_name]
    tool, turn_end = None, None
    tool_phases = {"PreToolUse": "before", "PostToolUse": "after_ok", "PostToolUseFailure": "after_fail"}
    if hook_name in tool_phases:
        tool, err = parse_tool(payload, tool_phases[hook_name])
        if err or tool is None:
            return None, None, False, err or f"解析 {hook_name} 失败"
        if hook_name == "PreToolUse" and can_short_circuit_pre_tool(tool):
            return None, workdir, True, None
    elif moment == "turn_end":
        turn_end, err = parse_turn_end(hook_name, payload)
        if err or turn_end is None:
            return None, None, False, err or "解析 TurnEnd 失败"

    subagent = None
    if agent_id is not None:
        subagent = {"id": agent_id, "kind": agent_type, "parent": None, "parent_is_root": False}
        if moment == "turn_end" and (turn_end is None or turn_end.get("background") is not True):
            subagent["moment"] = "end"

    req: dict = {
        "version": PROTOCOL_VERSION,
        "event": {
            "host": HOST_ID, "moment": moment, "hook_name": hook_name,
            "session": session, "subagent": subagent, "cwd": workdir,
            "tool": tool, "turn_end": turn_end, "raw": None,
        },
        "replies": {
            "context": hook_name in ("SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure"),
            "deny": hook_name == "PreToolUse",
            "continue": hook_name in ("Stop", "SubagentStop"),
        },
        "before_model": False,
        "foreground_hold": hook_name == "PreToolUse" and tool is not None and tool["name"] in FOREGROUND_HOLD_TOOLS and tool["background"] is not True,
        "wake": WAKE_CAPS,
        "wake_witness": {"kind": "keep"},
    }
    if subagent is not None:
        req["lookups"] = ["lineage"]
    if hook_name == "SessionStart":
        raw_src = payload.get("source")
        if isinstance(raw_src, str) and raw_src.strip():
            req["session_source"] = raw_src.strip()
    return req, workdir, False, None


def render_claude_reply(hook_name: str, resp1: dict, allowed_replies: dict) -> tuple[bytes | None, bool, str | None]:
    ack = resp1.get("ack")
    if not isinstance(ack, bool):
        return None, False, "aigit-agent 响应缺少合法布尔 ack 字段"
    reply = resp1.get("reply")
    if not isinstance(reply, dict):
        return None, ack, "aigit-agent 响应 reply 必须是 JSON 对象"
    kind = reply.get("kind")
    if kind == "nothing":
        return (None, True, "aigit-agent 对 nothing 回复要求 ack，拒绝确认") if ack else (b"", False, None)
    specs = {
        "context": ("text", "context", lambda v: {"hookSpecificOutput": {"hookEventName": hook_name, "additionalContext": v}}),
        "deny": ("reason", "deny", lambda v: {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": v}}),
        "continue": ("reason", "continue", lambda v: {"decision": "block", "reason": v}),
    }
    if kind not in specs:
        return None, ack, f"aigit-agent 返回未知回复类型：{kind!r}"
    field, cap_key, make_obj = specs[kind]
    val = reply.get(field)
    if not isinstance(val, str):
        return None, ack, f"aigit-agent {kind} 回复缺少字符串 {field}"
    if allowed_replies.get(cap_key) is not True:
        return None, ack, f"hook {hook_name} 不支持 {kind} 回复"
    if not val.strip():
        return (None, True, f"带 ack 的 {kind} 回复为空，拒绝确认") if ack else (b"", False, None)
    return encode_json_line(make_obj(val)), ack, None


def locate_agent_bin() -> str | None:
    override = os.environ.get("AIGIT_AGENT_BIN", "").strip()
    if override:
        return override
    import shutil
    found = shutil.which("aigit-agent")
    if found:
        return found
    aigit_exe = os.environ.get("AIGIT_EXE", "").strip()
    if aigit_exe:
        sibling = os.path.join(os.path.dirname(os.path.abspath(aigit_exe)), "aigit-agent.exe" if os.name == "nt" else "aigit-agent")
        if os.path.isfile(sibling):
            return sibling
    return None


def cmd_hook(args: list[str], resolve_self_path) -> int:
    if len(args) > 1:
        sys.stderr.write("用法：aigit-agent-claude-code hook [<HookEventName>]\n")
        return 2
    payload, err = read_stdin_json()
    if err or payload is None:
        sys.stderr.write(f"{HOST_ID}: {err}\n")
        return 1
    hook_name, code = resolve_hook_name(args[0] if args else None, payload)
    if code != 0 or hook_name is None:
        return code
    req, workdir, short_circuit, build_err = build_hook_request(hook_name, payload)
    if build_err is not None:
        sys.stderr.write(f"{HOST_ID}: {build_err}\n")
        return 1
    if short_circuit:
        return 0
    assert req is not None and workdir is not None
    agent_bin = locate_agent_bin()
    if not agent_bin:
        sys.stderr.write(f"{HOST_ID}: 找不到 aigit-agent 可执行文件\n")
        return 1

    def _lookup_lineage(_query: dict) -> dict | None:
        from .lineage import resolve_claude_lineage
        return resolve_claude_lineage(payload)

    lookup_handlers = (
        {"lineage": _lookup_lineage}
        if "lineage" in req.get("lookups", ())
        else None
    )
    from .json_wire import exchange_with_base
    return exchange_with_base(
        agent_bin, resolve_self_path(), workdir, hook_name, req,
        render_claude_reply, lookup_handlers=lookup_handlers,
    )
