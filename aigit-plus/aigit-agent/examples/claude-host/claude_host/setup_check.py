"""Read-only `.claude/settings.json` inspection, zero-write setup, and wake=false handler."""

import os
import shlex
import stat
import sys

from . import HOST_ID, PROGRAM_NAME, PROTOCOL_VERSION, SCOPES, SUPPORTED_HOOKS, WAKE_CAPS
from .json_wire import encode_json_line, is_v1, read_stdin_json, strict_json_loads, write_all_bytes

SETTINGS_REL = os.path.join(".claude", "settings.json")
MAX_SETTINGS_BYTES = 1024 * 1024
SUPPORTED_SET = frozenset(SUPPORTED_HOOKS)


def read_regular_bytes(path: str, max_bytes: int = MAX_SETTINGS_BYTES) -> tuple[bytes | None, str | None]:
    try:
        st = os.lstat(path)
    except OSError as err:
        return None, str(err)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        return None, "不是普通文件（符号链接或非普通文件）"
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(path, flags)
    except OSError as err:
        return None, str(err)
    try:
        fst = os.fstat(fd)
        if not stat.S_ISREG(fst.st_mode):
            return None, "不是普通文件"
        if fst.st_size > max_bytes:
            return None, f"超过只读核对上限（{max_bytes} 字节）"
        chunks, total = [], 0
        while chunk := os.read(fd, 65536):
            total += len(chunk)
            if total > max_bytes:
                return None, f"超过只读核对上限（{max_bytes} 字节）"
            chunks.append(chunk)
        return b"".join(chunks), None
    except OSError as err:
        return None, str(err)
    finally:
        os.close(fd)


def classify_command(cmd: str, program: str, ev_name: str) -> str:
    stripped = cmd.strip()
    if not stripped:
        return "other"
    if stripped in (f"{program} hook {ev_name}", f"{program} hook"):
        return "exact"
    try:
        tokens = shlex.split(stripped, posix=(os.name != "nt"))
    except ValueError:
        return "stale_program" if (program in stripped or PROGRAM_NAME in stripped) else "other"
    if not tokens:
        return "other"
    exe = tokens[0]
    if exe == program:
        return "exact" if tokens[1:] in (["hook", ev_name], ["hook"]) else "wrong_hook"
    if os.path.basename(exe) in {PROGRAM_NAME, os.path.basename(program)}:
        return "stale_program"
    return "other"


def _scan_event_entries(entries, program: str, ev_name: str) -> tuple[bool, bool, bool, bool]:
    """Return (malformed, has_exact, has_wrong_hook, has_stale)."""
    if not isinstance(entries, list):
        return True, False, False, False
    has_exact = has_wrong = has_stale = False
    for entry in entries:
        if not isinstance(entry, dict):
            return True, False, False, False
        inner = entry.get("hooks")
        if inner is None:
            if "command" in entry or "type" in entry:
                return True, False, False, False
            continue
        if not isinstance(inner, list):
            return True, False, False, False
        for h in inner:
            if not isinstance(h, dict):
                return True, False, False, False
            if h.get("type") == "command" and isinstance(h.get("command"), str):
                kind = classify_command(h["command"], program, ev_name)
                has_exact = has_exact or kind == "exact"
                has_wrong = has_wrong or kind == "wrong_hook"
                has_stale = has_stale or kind == "stale_program"
    return False, has_exact, has_wrong, has_stale


def inspect_claude_settings(workdir: str, program: str) -> dict:
    if not os.path.isdir(workdir):
        return {"state": "missing_dir", "reason": f"目录不存在：{workdir}"}
    dot_claude = os.path.join(workdir, ".claude")
    if os.path.lexists(dot_claude):
        st = os.lstat(dot_claude)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
            return {"state": "unknown", "reason": ".claude 是符号链接或非普通目录"}
    cfg_path = os.path.join(workdir, SETTINGS_REL)
    if not os.path.lexists(cfg_path):
        return {"state": "missing", "missing": list(SUPPORTED_HOOKS)}
    raw, read_err = read_regular_bytes(cfg_path)
    if read_err is not None or raw is None:
        return {"state": "unknown", "reason": f".claude/settings.json 不可安全读取：{read_err}"}
    try:
        cfg = strict_json_loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as err:
        return {"state": "unknown", "reason": f".claude/settings.json JSON 无效：{err}"}
    if not isinstance(cfg, dict):
        return {"state": "unknown", "reason": ".claude/settings.json 顶层必须是 JSON 对象"}
    hooks = cfg.get("hooks")
    if hooks is None:
        return {"state": "missing", "missing": list(SUPPORTED_HOOKS)}
    if not isinstance(hooks, dict):
        return {"state": "unknown", "reason": ".claude/settings.json 的 hooks 字段必须是 JSON 对象"}

    exact, missing, wrong, stale, extra, malformed = [], [], [], [], [], []
    for ev in SUPPORTED_HOOKS:
        if ev not in hooks:
            missing.append(ev)
            continue
        bad, ok_ex, ok_wr, ok_st = _scan_event_entries(hooks[ev], program, ev)
        if bad:
            malformed.append(ev)
            continue
        if ok_ex:
            exact.append(ev)
        else:
            missing.append(ev)
        if ok_wr:
            wrong.append(ev)
        if ok_st:
            stale.append(ev)
    for ev, entries in hooks.items():
        if ev in SUPPORTED_SET or not isinstance(entries, list):
            continue
        _, ok_ex, ok_wr, ok_st = _scan_event_entries(entries, program, ev)
        if ok_ex or ok_wr or ok_st:
            extra.append(ev)

    if malformed:
        return {"state": "unknown", "reason": f".claude/settings.json 事件结构异常：{', '.join(malformed)}"}
    if not exact and not wrong and not stale and not extra:
        return {"state": "missing", "missing": list(SUPPORTED_HOOKS)}
    if len(exact) == len(SUPPORTED_HOOKS) and not wrong and not stale and not extra:
        return {"state": "installed", "present": exact}
    return {"state": "incomplete", "present": exact, "missing": missing, "wrong": wrong, "stale": stale, "extra": extra}


def describe_incomplete(info: dict, for_remove: bool) -> str:
    parts = []
    if for_remove:
        present = info.get("present") or []
        if present:
            parts.append(f"仍存在本插件事件（{', '.join(present)}）")
    elif info.get("missing"):
        parts.append(f"缺失事件（{', '.join(info['missing'])}）")
    if info.get("stale"):
        parts.append(f"路径与已登记路径不一致（{', '.join(info['stale'])}）")
    if info.get("wrong"):
        parts.append(f"hook 参数不匹配（{', '.join(info['wrong'])}）")
    if info.get("extra"):
        parts.append(f"包含未支持的事件（{', '.join(info['extra'])}）")
    detail = "；".join(parts)
    if for_remove:
        return f".claude/settings.json {detail}；本样例零写入，请先手动移除这些条目后再重跑 aigit setup --host {HOST_ID} --remove"
    return f".claude/settings.json 配置不完整：{detail}；本样例零写入，请按 README 手动修正后重跑 aigit setup --host {HOST_ID}"


def emit_setup_reply(ok: bool, message: str, items: list[dict]) -> int:
    payload = {
        "version": PROTOCOL_VERSION, "id": HOST_ID, "ok": ok,
        "message": message, "items": items, "scopes": SCOPES, "wake": WAKE_CAPS,
    }
    try:
        write_all_bytes(sys.stdout.buffer, encode_json_line(payload))
    except OSError as err:
        sys.stderr.write(f"{HOST_ID}: 写出 setup 响应失败：{err}\n")
        return 1
    return 0 if ok else 1


def validate_setup_request(req: dict) -> tuple[str, list[str], str] | str:
    if not is_v1(req.get("version")):
        return f"不支持的协议版本：{req.get('version')!r}（仅支持 v{PROTOCOL_VERSION}）"
    req_id = req.get("id")
    if req_id != HOST_ID:
        extra = "（不能占用内置宿主 claude）" if req_id == "claude" else ""
        return f"宿主标识不匹配：仅支持 {HOST_ID!r}，收到 {req_id!r}{extra}"
    op = req.get("op")
    if op not in ("plan", "install", "check", "remove_plan", "remove"):
        return f"不支持的 setup 操作：{op!r}"
    if req.get("scope") != "project":
        return f"{HOST_ID} 仅支持 project 范围，不支持 scope={req.get('scope')!r}"
    dirs = req.get("dirs")
    if not isinstance(dirs, list):
        return "dirs 必须为绝对路径字符串数组"
    seen: set[str] = set()
    for d in dirs:
        if not isinstance(d, str) or not d or "\0" in d or not os.path.isabs(d) or d in seen:
            return f"dirs 必须逐项给出不重复的有效绝对路径：{d!r}"
        seen.add(d)
    prog = req.get("program")
    if not isinstance(prog, str) or "\0" in prog or not os.path.isabs(prog) or not os.path.isfile(prog) or not os.access(prog, os.X_OK):
        return f"program 必须指向存在且可执行的绝对路径：{prog!r}"
    return op, dirs, prog


def _build_item(workdir: str, info: dict, op: str) -> dict:
    st = info["state"]
    if op in ("plan", "check"):
        if st == "installed":
            return {"dir": workdir, "installed": True, "changed": False, "message": ".claude/settings.json 已核对完整接入 9 个事件与原样路径（零文件写入）"}
        if st == "missing":
            return {"dir": workdir, "installed": False, "changed": False, "message": f".claude/settings.json 缺失全部 9 个事件（{', '.join(SUPPORTED_HOOKS)}）；本样例零写入，请按 README 手动配置"}
        return {"dir": workdir, "installed": False, "changed": False, "message": describe_incomplete(info, for_remove=False)}
    if st in ("missing", "missing_dir"):
        msg = "目录不存在，无需手动移除" if st == "missing_dir" else ".claude/settings.json 中不存在本插件 hook（零文件写入）"
        return {"dir": workdir, "installed": False, "changed": False, "message": msg}
    msg = (
        f".claude/settings.json 仍存在 9 个本插件 hook；本样例零写入，请先手动移除后再执行 --remove"
        if st == "installed" else describe_incomplete(info, for_remove=True)
    )
    return {"dir": workdir, "installed": True, "changed": False, "message": msg}


def cmd_setup(args: list[str]) -> int:
    if args:
        return emit_setup_reply(False, "setup 子命令不接受额外参数", [])
    req, err = read_stdin_json()
    if err or req is None:
        return emit_setup_reply(False, err or "无效请求", [])
    validated = validate_setup_request(req)
    if isinstance(validated, str):
        return emit_setup_reply(False, validated, [])
    op, dirs, program = validated
    infos = [inspect_claude_settings(d, program) for d in dirs]

    problems: list[str] = []
    for d, info in zip(dirs, infos):
        st = info["state"]
        if st == "unknown":
            problems.append(f"{d}：{info['reason']}；本样例零写入，请手动检查修正 .claude/settings.json 后重试")
        elif st == "missing_dir" and op in ("plan", "install", "check"):
            problems.append(f"{d}：{info['reason']}")
        elif op == "install" and st != "installed":
            detail = (
                f".claude/settings.json 缺失全部 9 个事件（{', '.join(SUPPORTED_HOOKS)}）；本样例零写入且不谎报 installed=true，请按 README 手动配置后再运行 aigit setup --host {HOST_ID}"
                if st == "missing" else describe_incomplete(info, for_remove=False)
            )
            problems.append(f"{d}：{detail}")
        elif op == "remove" and st not in ("missing", "missing_dir"):
            detail = (
                f".claude/settings.json 仍存在 9 个本插件 hook（{', '.join(SUPPORTED_HOOKS)}）；本样例零写入且不谎报已卸载，请先手动移除这些条目后再运行 aigit setup --host {HOST_ID} --remove"
                if st == "installed" else describe_incomplete(info, for_remove=True)
            )
            problems.append(f"{d}：{detail}")
    if problems:
        return emit_setup_reply(False, "；".join(problems), [])

    if op == "install":
        items = [{"dir": d, "installed": True, "changed": False, "message": ".claude/settings.json 已核对完整接入 9 个事件与原样路径（零文件写入）"} for d in dirs]
        return emit_setup_reply(True, f"已只读核对 {len(items)} 个目录完整接入（零文件写入）", items)
    if op == "remove":
        items = [{"dir": d, "installed": False, "changed": False, "message": ".claude/settings.json 已确认无本插件 hook（零文件写入）；彻底移除请同时执行 git config --local --unset-all aigit-agent.host.claude-code.path"} for d in dirs]
        return emit_setup_reply(True, f"已只读核对 {len(items)} 个目录无本插件 hook（零文件写入）", items)
    items = [_build_item(d, info, op) for d, info in zip(dirs, infos)]
    return emit_setup_reply(True, f"{op} 只读核对完成（{len(items)} 个目录，零文件写入）", items)


def cmd_wake(args: list[str]) -> int:
    def reply(msg: str, exit_code: int) -> int:
        try:
            write_all_bytes(sys.stdout.buffer, encode_json_line({
                "version": PROTOCOL_VERSION, "id": HOST_ID, "outcome": "failed", "message": msg,
            }))
        except OSError:
            return 1
        return exit_code

    if args:
        return reply("wake 子命令不接受额外参数", 1)
    req, err = read_stdin_json()
    if err or req is None:
        return reply(err or "无效请求", 1)
    if not is_v1(req.get("version")) or req.get("id") != HOST_ID:
        return reply(f"wake 协议版本或宿主标识不匹配（期望 v{PROTOCOL_VERSION} 和 {HOST_ID}）", 1)
    return reply("claude-code 样例适配器声明 wake=false，不支持反向叫醒", 0)
