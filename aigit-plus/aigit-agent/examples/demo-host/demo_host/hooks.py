"""Native hook bridge (`BeforeTool` fast short-circuit + bidirectional JSON + ack)."""

import contextlib
import json
import os
import shutil
import subprocess
import sys

from .common import (
    CONFIG_HOOKS,
    PROTOCOL_VERSION,
    WAKE_CAPS,
    eprint,
    is_v1,
    opt_str,
    read_stdin_json,
    write_json_line,
)

MOMENT_MAP = {k: k for k in CONFIG_HOOKS} | {"turn_end_final": "turn_end"}
ORDINARY_BEFORE_TOOLS = {"edit", "read", "search"}
FOREGROUND_HOLD_TOOLS = {"shell", "bash", "run"}
WHOLE_FILE_WRITE_TOOLS = {"write"}
NON_WRITING_TOOLS = {"read", "search"}
RANGE_ARG_KEYS = ("start_line", "end_line", "offset", "limit")


def resolve_hook_name(cli_hook: str | None, payload: dict) -> tuple[str | None, int]:
    cli = cli_hook.strip() if isinstance(cli_hook, str) and cli_hook.strip() else None
    if cli_hook is not None and cli is None:
        return None, eprint("hook 参数不能为空", 2)
    body_names: list[str] = []
    for key in ("hook", "event"):
        if (val := payload.get(key)) is None:
            continue
        if not isinstance(val, str) or not val.strip():
            return None, eprint(f"{key} 必须是非空字符串")
        body_names.append(val.strip())
    if len(set(body_names)) > 1:
        return None, eprint(f"输入 hook '{body_names[0]}' 与 event '{body_names[1]}' 不一致", 2)
    body = body_names[0] if body_names else None
    if cli and body and cli != body:
        return None, eprint(f"CLI hook '{cli}' 与输入 '{body}' 不一致", 2)
    return ((cli or body), 0) if (cli or body) else (None, eprint("缺少 hook 名称"))


def collect_nonempty_strs(boxes: list[dict], keys: tuple[str, ...]) -> tuple[list[str], bool]:
    out, malformed = [], False
    for box in boxes:
        for key in keys:
            if (val := box.get(key)) is None:
                continue
            if not isinstance(val, str) or not val.strip():
                malformed = True
            elif val.strip() not in out:
                out.append(val.strip())
    return out, malformed


def inspect_tool_call(payload: dict) -> dict:
    names, name_malformed = collect_nonempty_strs([payload], ("tool_name", "name"))
    args_malformed = any(payload.get(k) is not None and not isinstance(payload.get(k), dict) for k in ("tool_input", "arguments"))
    arg_dicts = [payload[k] for k in ("tool_input", "arguments") if isinstance(payload.get(k), dict)]
    bg_vals = [box[k] for box in (*arg_dicts, payload) for k in ("run_in_background", "background") if box.get(k) is not None]
    bg_true = any(v is True for v in bg_vals)
    bg_unknown = args_malformed or any(not isinstance(v, bool) for v in bg_vals)
    paths, path_malformed = collect_nonempty_strs(arg_dicts, ("path", "file_path"))
    name_ambiguous = name_malformed or len(names) != 1
    return {
        "names": names, "name_ambiguous": name_ambiguous, "args_malformed": args_malformed,
        "arg_dicts": arg_dicts, "paths": paths, "path_malformed": path_malformed,
        "bg_true": bg_true, "bg_unknown": bg_unknown,
        "bg_explicit_false": bool(bg_vals) and not bg_true and not bg_unknown,
        "has_task_id": payload.get("task_id") is not None,
        "is_ordinary": not name_ambiguous and names[0] in ORDINARY_BEFORE_TOOLS,
        "is_whole_file": any(n in WHOLE_FILE_WRITE_TOOLS for n in names),
        "is_fg_hold": any(n in FOREGROUND_HOLD_TOOLS for n in names),
    }


def can_short_circuit_before_tool(hook_name: str, payload: dict) -> bool:
    if hook_name != "before_tool":
        return False
    info = inspect_tool_call(payload)
    return info["is_ordinary"] and not (info["args_malformed"] or info["has_task_id"] or info["bg_true"] or info["bg_unknown"])


def resolve_tool_background(info: dict) -> bool | None:
    if info["bg_true"]:
        return True
    if info["bg_unknown"] or (not info["bg_explicit_false"] and (info["name_ambiguous"] or info["has_task_id"])):
        return None
    if info["bg_explicit_false"]:
        return False
    name = info["names"][0]
    return False if (name in ORDINARY_BEFORE_TOOLS or (name in WHOLE_FILE_WRITE_TOOLS and info["paths"] and not info["path_malformed"])) else None


def resolve_tool_ok(payload: dict, after: bool) -> bool | None:
    if not after:
        return None
    raw_ok, raw_err = payload.get("ok"), payload.get("is_error")
    if (raw_ok is not None and not isinstance(raw_ok, bool)) or (raw_err is not None and not isinstance(raw_err, bool)):
        return None
    if raw_ok is not None and raw_err is not None:
        return raw_ok if raw_ok == (not raw_err) else None
    return raw_ok if raw_ok is not None else (not raw_err if raw_err is not None else None)


def parse_tool(payload: dict, after: bool, info: dict | None = None) -> dict:
    info = info if info is not None else inspect_tool_call(payload)
    names, paths, arg_dicts = info["names"], info["paths"], info["arg_dicts"]
    ambiguous, name = info["name_ambiguous"] or info["args_malformed"], (names[0] if names else "unknown")
    writes = [] if (not ambiguous and name in NON_WRITING_TOOLS) else (paths if (not ambiguous and name in ("edit", "write") and paths and not info["path_malformed"]) else None)
    reads, read_ranges = [], []
    if not ambiguous and name == "read" and len(paths) == 1 and not info["path_malformed"]:
        if not any(b.get(k) is not None for b in arg_dicts for k in RANGE_ARG_KEYS):
            reads = [paths[0]]
        elif not any(b.get(k) is not None for b in arg_dicts for k in ("offset", "limit")):
            starts = [b["start_line"] for b in arg_dicts if b.get("start_line") is not None]
            ends = [b["end_line"] for b in arg_dicts if b.get("end_line") is not None]
            if len(starts) == 1 and len(ends) == 1 and all(isinstance(v, int) and not isinstance(v, bool) and v >= 1 for v in (starts[0], ends[0])) and ends[0] >= starts[0]:
                read_ranges = [{"path": paths[0], "start": starts[0], "end": ends[0]}]
    tool = {
        "name": name, "id": opt_str(payload, "call_id", "tool_call_id"), "writes": writes,
        "whole_file_writes": paths if info["is_whole_file"] and paths else [],
        "reads": reads, "read_ranges": read_ranges, "looks": paths if (not ambiguous and name in ("read", "search") and paths) else [],
        "command": next((c for b in arg_dicts if (c := opt_str(b, "command"))), None) if info["is_fg_hold"] else None,
        "ok": resolve_tool_ok(payload, after), "background": resolve_tool_background(info),
    }
    if (tid := opt_str(payload, "task_id")):
        tool["task_id"] = tid
    return tool


def parse_turn_end(hook_name: str, payload: dict) -> dict:
    raw, err_v = opt_str(payload, "outcome"), payload.get("error")
    has_err = False if (err_v is None or err_v is False) else (bool(err_v.strip()) if isinstance(err_v, str) else (bool(err_v) if isinstance(err_v, (list, dict)) else True))
    outcome = "failed" if (payload.get("failed") is True or has_err) else (raw if raw in ("normal", "failed", "unknown") else "unknown")
    can_cont = False if (hook_name == "turn_end_final" or payload.get("can_reply") is False) else (payload.get("can_continue", True) is True)
    out: dict = {"outcome": outcome, "can_continue": can_cont, "continued": payload.get("continued") is True}
    if isinstance(payload.get("background"), bool):
        out["background"] = payload["background"]
    return out


def build_wake_witness(moment, payload: dict, subagent: dict | None) -> dict:
    if subagent is not None or moment == "session_end":
        return {"kind": "keep"}
    if (addr := opt_str(payload, "wake_address")):
        return {"kind": "address", "address": addr}
    if not (inbox := opt_str(payload, "wake_inbox")):
        return {"kind": "keep"}
    outcome = opt_str(payload, "wake_outcome")
    if payload.get("wake_bind_session") or outcome:
        spec: dict = {"inbox": inbox}
        if payload.get("wake_bind_session") and (sess := opt_str(payload, "session", "session_id")):
            spec["session"] = sess
        if outcome:
            spec["force_outcome"] = outcome
        return {"kind": "address", "address": json.dumps(spec, ensure_ascii=False, separators=(",", ":"))}
    return {"kind": "address", "address": inbox}


def build_replies(moment, payload: dict, turn_end: dict | None) -> dict:
    if payload.get("can_reply") is False or moment == "session_end":
        return {"context": False, "deny": False, "continue": False}
    if isinstance(r := payload.get("replies"), dict):
        return {k: r.get(k) is True for k in ("context", "deny", "continue")}
    if moment == "turn_end":
        return {"context": False, "deny": False, "continue": bool(turn_end and turn_end.get("can_continue"))}
    if moment == "before_tool":
        return {"context": True, "deny": payload.get("can_deny", True) is True, "continue": False}
    return {"context": moment in ("session_start", "turn_start", "before_model", "after_tool"), "deny": False, "continue": False}


def build_hook_input(host_id: str, hook_name: str, payload: dict, workdir: str) -> dict | None:
    if hook_name == "task_update":
        st = opt_str(payload, "state")
        tu: dict = {"state": st if st in ("running", "finished", "unknown") else "unknown"}
        if (tid := opt_str(payload, "task_id")):
            tu["task_id"] = tid
        moment: object = {"task_update": tu}
    elif hook_name in MOMENT_MAP:
        moment = MOMENT_MAP[hook_name]
    else:
        return None
    turn_end = parse_turn_end(hook_name, payload) if moment == "turn_end" else None
    tool_info = inspect_tool_call(payload) if moment in ("before_tool", "after_tool") else None
    tool = parse_tool(payload, moment == "after_tool", tool_info) if tool_info is not None else None
    subagent = None
    if isinstance(sa := payload.get("subagent"), dict):
        subagent = {"id": opt_str(sa, "id"), "kind": opt_str(sa, "kind"), "parent": opt_str(sa, "parent"), "parent_is_root": sa.get("parent_is_root") is True}
        if moment == "turn_end" and (turn_end is None or turn_end.get("background") is not True):
            subagent["moment"] = "end"
    wake_cfg = payload.get("wake") if isinstance(payload.get("wake"), dict) else WAKE_CAPS
    out: dict = {
        "version": PROTOCOL_VERSION,
        "event": {"host": host_id, "moment": moment, "hook_name": hook_name, "session": opt_str(payload, "session", "session_id"), "subagent": subagent, "cwd": workdir, "tool": tool, "turn_end": turn_end, "raw": None},
        "replies": build_replies(moment, payload, turn_end), "before_model": True,
        "foreground_hold": moment == "before_tool" and bool(tool_info and tool and tool_info["is_fg_hold"] and tool.get("background") is not True),
        "wake_witness": build_wake_witness(moment, payload, subagent),
        "wake": {"can_wake": wake_cfg.get("can_wake", True) is True, "checks_idle": wake_cfg.get("checks_idle", True) is True},
    }
    if moment == "session_start" and (src := opt_str(payload, "source")):
        out["session_source"] = src
    return out


def finish_proc(proc: subprocess.Popen, err_msg: str | None = None) -> tuple[int, str]:
    if proc.stdin and not proc.stdin.closed:
        with contextlib.suppress(OSError):
            proc.stdin.close()
    err_text = proc.stderr.read() if proc.stderr else ""
    try:
        code = proc.wait(timeout=30)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)
        code = 1
    if err_msg:
        eprint(err_msg)
    return code, err_text


def send_and_recv(proc: subprocess.Popen, obj: dict, err_prefix: str) -> dict | None:
    assert proc.stdin is not None and proc.stdout is not None
    try:
        write_json_line(proc.stdin, obj)
        line = proc.stdout.readline()
    except OSError as err:
        finish_proc(proc, f"{err_prefix}：{err}")
        return None
    try:
        parsed = json.loads(line) if line else None
    except json.JSONDecodeError:
        return {}
    return parsed if isinstance(parsed, dict) and is_v1(parsed.get("version")) else {}


def parse_base_reply(resp1: dict, allowed_replies: dict) -> tuple[str | None, bool, str | None]:
    raw_ack, reply = resp1.get("ack"), resp1.get("reply")
    if not isinstance(raw_ack, bool):
        return None, False, "aigit-agent 响应缺少合法布尔 ack 字段"
    if not isinstance(reply, dict):
        return None, raw_ack, "aigit-agent 响应 reply 必须是 JSON 对象"
    kind = reply.get("kind")
    if kind == "nothing":
        return (None, True, "aigit-agent 对 nothing 回复要求 ack，拒绝虚报已写出") if raw_ack else ("", False, None)
    field_map = {"context": ("text", "context"), "deny": ("reason", "deny"), "continue": ("reason", "continue")}
    if kind not in field_map:
        return None, raw_ack, f"aigit-agent 返回未知回复类型：{kind!r}"
    field, cap_key = field_map[kind]
    val = reply.get(field)
    if not isinstance(val, str):
        return None, raw_ack, f"aigit-agent {kind} 回复缺少字符串字段 {field}"
    if not val.strip() or allowed_replies.get(cap_key) is not True:
        why = f"aigit-agent 带 ack 的 {kind} 回复内容为空" if not val.strip() else f"当前 hook 不支持承接带 ack 的 {kind} 回复"
        return (None, True, f"{why}，拒绝虚报已写出") if raw_ack else ("", False, None)
    return json.dumps({"action": kind, field: val}, ensure_ascii=False) + "\n", raw_ack, None


def reject_ack(proc: subprocess.Popen, ack: bool, err_msg: str) -> int:
    if ack and proc.stdin and proc.stdout:
        with contextlib.suppress(OSError):
            write_json_line(proc.stdin, {"version": PROTOCOL_VERSION, "written": False})
            proc.stdout.readline()
    finish_proc(proc, err_msg)
    return 1


def exchange_with_base(agent_bin: str, host_id: str, program: str, workdir: str, hook_input: dict, drop_ack: str | None) -> int:
    try:
        proc = subprocess.Popen(
            [agent_bin, "host", "hook", host_id, program], cwd=workdir,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", bufsize=1,
        )
    except OSError as err:
        return eprint(f"无法启动 {agent_bin}：{err}")
    resp1 = send_and_recv(proc, hook_input, "与 aigit-agent 通信失败")
    if resp1 is None:
        return 1
    if resp1.get("ok") is not True:
        code, err_text = finish_proc(proc)
        return eprint(resp1.get("message") or err_text.strip() or "aigit-agent 返回失败或协议异常", code or 1)
    native_out, ack, parse_err = parse_base_reply(resp1, hook_input.get("replies") or {})
    if parse_err is not None or native_out is None:
        return reject_ack(proc, ack, parse_err or "aigit-agent 回复协议异常")
    if ack and drop_ack == "before_write":
        finish_proc(proc, "注入断开丢回执（写出前断开）")
        return 1
    if native_out:
        try:
            sys.stdout.write(native_out)
            sys.stdout.flush()
        except OSError as err:
            return reject_ack(proc, ack, f"写出原生回复失败：{err}")
    if not ack:
        code, err_text = finish_proc(proc)
        return eprint(f"aigit-agent 退出非零（exit={code}）{err_text}", code) if code != 0 else 0
    if drop_ack == "after_write":
        finish_proc(proc, "注入断开丢回执（写出后未发回执）")
        return 1
    resp2 = send_and_recv(proc, {"version": PROTOCOL_VERSION, "written": True}, "发送回执失败")
    if resp2 is None:
        return 1
    code, err_text = finish_proc(proc)
    return eprint(f"aigit-agent 确认回复异常 {err_text}", code or 1) if (resp2.get("ok") is not True or not isinstance(resp2.get("confirmed"), bool)) else code


def cmd_hook(args: list[str], host_id: str) -> int:
    if len(args) > 1:
        sys.stderr.write("用法：aigit-agent-demo hook [<hook_name>]\n")
        return 2
    payload, err = read_stdin_json()
    if err or payload is None:
        return eprint(err or "无效输入")
    hook_name, code = resolve_hook_name(args[0] if args else None, payload)
    if code != 0 or hook_name is None or can_short_circuit_before_tool(hook_name, payload):
        return code
    workdir = opt_str(payload, "cwd") or os.getcwd()
    if not os.path.isdir(workdir):
        return eprint(f"工作目录不存在：{workdir}")
    if (hook_input := build_hook_input(host_id, hook_name, payload, workdir)) is None:
        return 0
    aigit_exe = os.environ.get("AIGIT_EXE", "").strip()
    sibling = os.path.join(os.path.dirname(os.path.abspath(aigit_exe)), "aigit-agent.exe" if os.name == "nt" else "aigit-agent") if aigit_exe else ""
    agent_bin = os.environ.get("AIGIT_AGENT_BIN", "").strip() or shutil.which("aigit-agent") or (sibling if os.path.isfile(sibling) else "")
    if not agent_bin:
        return eprint("找不到 aigit-agent 可执行文件")
    fault, env_drop = opt_str(payload, "fault"), os.environ.get("AIGIT_DEMO_DROP_ACK", "").strip().lower()
    drop_ack = (
        "before_write" if (fault in ("drop_ack", "drop_ack_before_write") or payload.get("inject_drop_ack") is True or env_drop in ("1", "true", "before_write", "drop_ack"))
        else ("after_write" if (fault == "drop_ack_after_write" or env_drop in ("after_write", "drop_ack_after_write")) else None)
    )
    return exchange_with_base(agent_bin, host_id, os.path.abspath(sys.argv[0]), workdir, hook_input, drop_ack)
