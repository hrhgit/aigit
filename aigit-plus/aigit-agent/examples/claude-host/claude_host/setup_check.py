"""Read-only `.claude/settings*.json` inspection, zero-write setup, and wake=false handler."""

import os
import stat
import sys

from . import HOST_ID, PROTOCOL_VERSION, SCOPES, SUPPORTED_HOOKS, WAKE_CAPS
from .hook_command import classify_command
from .json_wire import encode_json_line, is_v1, read_stdin_json, strict_json_loads, write_all_bytes

SETTINGS_REL = os.path.join(".claude", "settings.json")
LOCAL_SETTINGS_REL = os.path.join(".claude", "settings.local.json")
PROJECT_SETTINGS_RELS = (
    (".claude/settings.json", SETTINGS_REL),
    (".claude/settings.local.json", LOCAL_SETTINGS_REL),
)
MAX_SETTINGS_BYTES = 1024 * 1024
SUPPORTED_SET = frozenset(SUPPORTED_HOOKS)
CATCH_ALL_MATCHERS = frozenset({"", "*", ".*", "^.*$"})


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


def _empty_event_stats() -> dict:
    return {"exact_total": 0, "exact_covering": 0, "exact_narrow": 0, "unquoted": False, "wrong": False, "stale": False}


def _stats_has_ours(stats: dict) -> bool:
    return bool(stats["exact_total"] or stats["unquoted"] or stats["wrong"] or stats["stale"])


def _merge_event_stats(dst: dict, src: dict) -> None:
    dst["exact_total"] += src["exact_total"]
    dst["exact_covering"] += src["exact_covering"]
    dst["exact_narrow"] += src["exact_narrow"]
    for key in ("unquoted", "wrong", "stale"):
        dst[key] = dst[key] or src[key]


def _scan_event_entries(entries, program: str, ev_name: str, stats: dict) -> bool:
    """Merge findings into `stats`; return True iff the event structure is malformed."""
    if not isinstance(entries, list):
        return True
    for entry in entries:
        if not isinstance(entry, dict):
            return True
        matcher = entry.get("matcher")
        if matcher is not None and not isinstance(matcher, str):
            return True
        entry_covers_all = matcher is None or matcher in CATCH_ALL_MATCHERS
        inner = entry.get("hooks")
        if inner is None:
            if "command" in entry or "type" in entry:
                return True
            continue
        if not isinstance(inner, list):
            return True
        for h in inner:
            if not isinstance(h, dict):
                return True
            cond = h.get("if")
            if cond is not None and not isinstance(cond, str):
                return True
            hook_unrestricted = cond is None or cond == ""
            if h.get("type") != "command":
                continue
            raw_cmd = h.get("command")
            if not isinstance(raw_cmd, str):
                return True
            kind = classify_command(raw_cmd, program, ev_name)
            if kind == "exact":
                stats["exact_total"] += 1
                stats["exact_covering" if (entry_covers_all and hook_unrestricted) else "exact_narrow"] += 1
            elif kind == "unquoted_program":
                stats["unquoted"] = True
            elif kind == "wrong_hook":
                stats["wrong"] = True
            elif kind == "stale_program":
                stats["stale"] = True
    return False


def _load_project_settings_file(workdir: str, label: str, rel_path: str) -> tuple[dict | None, str | None]:
    cfg_path = os.path.join(workdir, rel_path)
    if not os.path.lexists(cfg_path):
        return None, None
    raw, read_err = read_regular_bytes(cfg_path)
    if read_err is not None or raw is None:
        return None, f"{label} 不可安全读取：{read_err}"
    try:
        cfg = strict_json_loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as err:
        return None, f"{label} JSON 无效：{err}"
    if not isinstance(cfg, dict):
        return None, f"{label} 顶层必须是 JSON 对象"
    if "disableAllHooks" in cfg and not isinstance(cfg["disableAllHooks"], bool):
        return None, f"{label} 的 disableAllHooks 字段必须是布尔值"
    hooks = cfg.get("hooks")
    if hooks is not None and not isinstance(hooks, dict):
        return None, f"{label} 的 hooks 字段必须是 JSON 对象"
    return cfg, None


def _merge_file_hooks(hooks: dict, label: str, program: str, per_ev: dict, malformed: list[str], extra: list[str]) -> bool:
    file_has_ours = False
    for ev in SUPPORTED_HOOKS:
        if ev not in hooks:
            continue
        ev_stats = _empty_event_stats()
        if _scan_event_entries(hooks[ev], program, ev, ev_stats):
            malformed.append(f"{label}:{ev}")
            continue
        if _stats_has_ours(ev_stats):
            file_has_ours = True
        _merge_event_stats(per_ev[ev], ev_stats)
    for ev, entries in hooks.items():
        if ev in SUPPORTED_SET or not isinstance(entries, list):
            continue
        ex_stats = _empty_event_stats()
        _scan_event_entries(entries, program, ev, ex_stats)
        if _stats_has_ours(ex_stats):
            file_has_ours = True
            if ev not in extra:
                extra.append(ev)
    return file_has_ours


def _summarize_inspection(per_ev: dict, extra: list[str], sources: list[str], disabled: bool) -> dict:
    present, missing, duplicate, uncovered, unquoted, wrong, stale = [], [], [], [], [], [], []
    for ev in SUPPORTED_HOOKS:
        s = per_ev[ev]
        if s["exact_covering"] == 1 and s["exact_total"] == 1 and s["exact_narrow"] == 0:
            present.append(ev)
        if s["exact_total"] > 1:
            duplicate.append(ev)
        if s["exact_narrow"] > 0:
            uncovered.append(ev)
        if s["unquoted"]:
            unquoted.append(ev)
        if s["wrong"]:
            wrong.append(ev)
        if s["stale"]:
            stale.append(ev)
        if not _stats_has_ours(s):
            missing.append(ev)
    if not (any(_stats_has_ours(s) for s in per_ev.values()) or extra):
        return {"state": "missing", "missing": list(SUPPORTED_HOOKS), "sources": []}
    if len(present) == len(SUPPORTED_HOOKS) and not (duplicate or uncovered or unquoted or wrong or stale or extra or disabled):
        return {"state": "installed", "present": present, "sources": sources}
    return {
        "state": "incomplete", "present": present, "missing": missing, "duplicate": duplicate,
        "uncovered": uncovered, "unquoted": unquoted, "wrong": wrong, "stale": stale,
        "extra": extra, "disabled": disabled, "sources": sources,
    }


def inspect_claude_settings(workdir: str, program: str) -> dict:
    if not os.path.isdir(workdir):
        return {"state": "missing_dir", "reason": f"目录不存在：{workdir}"}
    dot_claude = os.path.join(workdir, ".claude")
    if os.path.lexists(dot_claude):
        st = os.lstat(dot_claude)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
            return {"state": "unknown", "reason": ".claude 是符号链接或非普通目录"}

    per_ev = {ev: _empty_event_stats() for ev in SUPPORTED_HOOKS}
    malformed, extra, sources = [], [], []
    disabled = False
    for label, rel_path in PROJECT_SETTINGS_RELS:
        cfg, err = _load_project_settings_file(workdir, label, rel_path)
        if err is not None:
            return {"state": "unknown", "reason": err}
        if cfg is None:
            continue
        if "disableAllHooks" in cfg:
            disabled = cfg["disableAllHooks"]
        hooks = cfg.get("hooks")
        if hooks is not None and _merge_file_hooks(hooks, label, program, per_ev, malformed, extra):
            sources.append(label)
    if malformed:
        return {"state": "unknown", "reason": f"事件结构异常：{', '.join(malformed)}"}
    return _summarize_inspection(per_ev, extra, sources, disabled)


def _sources_label(info: dict) -> str:
    sources = info.get("sources") or []
    return " / ".join(sources) if sources else ".claude/settings.json"


def describe_incomplete(info: dict, for_remove: bool) -> str:
    specs = (
        (("present", "仍存在本插件事件"), ("duplicate", "仍存在重复的本插件命令"),
         ("uncovered", "仍存在带局部匹配条件的本插件事件"), ("unquoted", "仍存在含空格未加引号的本插件命令"))
        if for_remove else
        (("missing", "缺失事件"), ("duplicate", "同一宿主命令重复配置"),
         ("uncovered", "匹配条件未覆盖全部"), ("unquoted", "含空格路径未正确加引号"))
    ) + (
        ("stale", "路径与已登记路径不一致"),
        ("wrong", "hook 参数或命令格式不匹配"),
        ("extra", "包含未支持的事件"),
    )
    parts = [f"{title}（{', '.join(info[key])}）" for key, title in specs if info.get(key)]
    if not for_remove and info.get("disabled"):
        parts.append("配置启用了 disableAllHooks，hook 不会生效")
    detail, label = "；".join(parts), _sources_label(info)
    if for_remove:
        return f"{label} {detail}；本样例零写入，请先手动移除这些条目后再重跑 aigit setup --host {HOST_ID} --remove"
    return f"{label} 配置不完整：{detail}；本样例零写入，请按 README 手动修正后重跑 aigit setup --host {HOST_ID}"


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
    st, label = info["state"], _sources_label(info)
    if op in ("plan", "check"):
        if st == "installed":
            return {"dir": workdir, "installed": True, "changed": False, "message": f"{label} 已核对完整接入 9 个事件与原样路径（零文件写入）"}
        if st == "missing":
            return {"dir": workdir, "installed": False, "changed": False, "message": f".claude/settings.json 缺失全部 9 个事件（{', '.join(SUPPORTED_HOOKS)}）；本样例零写入，请按 README 手动配置"}
        return {"dir": workdir, "installed": False, "changed": False, "message": describe_incomplete(info, for_remove=False)}
    if st in ("missing", "missing_dir"):
        msg = "目录不存在，无需手动移除" if st == "missing_dir" else ".claude/settings.json 中不存在本插件 hook（零文件写入）"
        return {"dir": workdir, "installed": False, "changed": False, "message": msg}
    msg = (
        f"{label} 仍存在 9 个本插件 hook；本样例零写入，请先手动移除后再执行 --remove"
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
            problems.append(f"{d}：{info['reason']}；本样例零写入，请手动检查修正 .claude/settings.json（或 .claude/settings.local.json）后重试")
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
                f"{_sources_label(info)} 仍存在 9 个本插件 hook（{', '.join(SUPPORTED_HOOKS)}）；本样例零写入且不谎报已卸载，请先手动移除这些条目后再运行 aigit setup --host {HOST_ID} --remove"
                if st == "installed" else describe_incomplete(info, for_remove=True)
            )
            problems.append(f"{d}：{detail}")
    if problems:
        return emit_setup_reply(False, "；".join(problems), [])

    if op == "install":
        items = [{"dir": d, "installed": True, "changed": False, "message": f"{_sources_label(info)} 已核对完整接入 9 个事件与原样路径（零文件写入）"} for d, info in zip(dirs, infos)]
        return emit_setup_reply(True, f"已只读核对 {len(items)} 个目录完整接入（零文件写入）", items)
    if op == "remove":
        items = [{"dir": d, "installed": False, "changed": False, "message": ".claude/settings.json 与 .claude/settings.local.json 均已确认无本插件 hook（零文件写入）；彻底移除请同时执行 git config --local --unset-all aigit-agent.host.claude-code.path"} for d in dirs]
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
