from __future__ import annotations
"""Project-scope exclusive config setup (plan/install/check/remove_plan/remove)."""

import contextlib
import json
import os
import shlex
import sys
from pathlib import Path

from .common import (
    BLOCKING_SETUP_STATES,
    CONFIG_DIR_REL,
    CONFIG_FILE_REL,
    EXCLUDE_LINE,
    PROTOCOL_VERSION,
    SCOPES,
    WAKE_CAPS,
    atomic_write_bytes,
    evidence_payload,
    git_ls_paths,
    inspect_evidence,
    is_real_dir,
    is_v1,
    native_config,
    norm_real,
    read_regular_bytes,
    read_stdin_json,
    resolve_worktree_git,
    sha256_digest,
    unlink_regular_if_exists,
    write_json_line,
)
from .exclude import (
    commit_demo_exclude_add,
    commit_demo_exclude_remove,
    plan_remove_exclude,
    plan_repo_exclude,
    rollback_demo_exclude,
)


def setup_reply(host_id: str, ok: bool, message: str, items: list[dict]) -> int:
    write_json_line(sys.stdout, {
        "version": PROTOCOL_VERSION, "id": host_id, "ok": ok,
        "message": message, "items": items, "scopes": SCOPES, "wake": WAKE_CAPS,
    })
    return 0 if ok else 1


def setup_item(workdir: str, installed: bool, changed: bool, message: str) -> dict:
    return {"dir": workdir, "installed": installed, "changed": changed, "message": message}


def is_demo_template_bytes(raw: bytes, host_id: str, program: str) -> bool:
    if raw == native_config(host_id, program)[1]:
        return True
    try:
        parsed = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return False
    old_prog = parsed.get("program") if isinstance(parsed, dict) else None
    return isinstance(old_prog, str) and os.path.isabs(old_prog) and parsed == native_config(host_id, old_prog)[0]


def inspect_dir(workdir: str, host_id: str, program: str) -> dict:
    if not os.path.isdir(workdir):
        return {"state": "missing_dir", "reason": f"目录不存在：{workdir}", "fix": "请确认目录路径后重试"}
    git_info, git_err = resolve_worktree_git(workdir)
    if git_info is None:
        return {"state": "not_git_worktree", "reason": git_err or "无效 Git 工作树", "fix": f"请确认 {workdir} 为 Git 工作树根目录后重试"}
    cfg_dir, cfg_path = os.path.join(workdir, CONFIG_DIR_REL), os.path.join(workdir, CONFIG_FILE_REL)
    ev, rerun = inspect_evidence(git_info, host_id), f"再运行 `aigit setup --host {host_id}`"
    q_cfg, q_ev = shlex.quote(cfg_path), shlex.quote(ev["path"])
    fail = lambda st, reason, fix: {"state": st, "git": git_info, "ev": ev, "reason": reason, "fix": fix}
    if ev["state"] == "corrupt":
        rm_cfg = f"，确认 {cfg_path} 无自定义内容后备份或删掉 `rm -f {q_cfg}`" if os.path.lexists(cfg_path) else ""
        return fail("evidence_corrupt", ev["reason"], f"请核对后移除损坏证据 `rm -f {q_ev}`{rm_cfg}，{rerun}")
    if os.path.lexists(cfg_dir) and not is_real_dir(cfg_dir):
        return fail("conflict", f"{CONFIG_DIR_REL} 是符号链接或非普通目录", f"请先检查并移走 {cfg_dir}，{rerun}")
    tracked = git_ls_paths(workdir, [])
    if tracked is None or tracked:
        return fail(
            "conflict",
            f"{CONFIG_FILE_REL} 已被 Git 跟踪" if tracked else f"无法确认 {CONFIG_FILE_REL} 是否已被 Git 跟踪",
            f"请先取消跟踪或移走 {cfg_path}，{rerun}" if tracked else f"请检查 {workdir} 的 Git 索引状态后重试",
        )
    if not os.path.lexists(cfg_path):
        return {"state": "absent", "git": git_info, "ev": ev}
    raw, read_err = read_regular_bytes(cfg_path)
    if read_err is not None or raw is None:
        return fail("conflict", f"{CONFIG_FILE_REL} 是符号链接或非普通文件（{read_err}）", f"请先检查并移走 {cfg_path}，{rerun}")
    if ev["state"] != "valid":
        if is_demo_template_bytes(raw, host_id, program):
            return fail(
                "unowned_legacy",
                f"{CONFIG_FILE_REL} 已存在但当前工作树 git 目录缺少归属证据（{ev['path']}），可能是预置同内容文件或旧版无证据安装，拒绝猜测归属",
                f"请核对 {cfg_path} 无自定义内容后执行 `rm -f {q_cfg}`（或先备份移走），{rerun} 重新安装",
            )
        return fail("conflict", f"{CONFIG_FILE_REL} 含有非本适配器独占内容且无归属证据", f"请先备份或移走 {cfg_path}，{rerun}")
    if sha256_digest(raw) != ev["digest"]:
        return fail("tampered", f"{CONFIG_FILE_REL} 安装后已被修改（摘要与归属证据 {ev['path']} 不符）", f"请先备份或移走已修改的 {cfg_path}，{rerun}")
    return {"state": "installed", "git": git_info, "ev": ev} if ev["program"] == program else {"state": "drifted", "git": git_info, "ev": ev, "old_program": ev["program"]}


def group_by_repo(dirs: list[str], infos: list[dict]) -> dict[str, list[str]]:
    groups: dict[str, list[str]] = {}
    for d, info in zip(dirs, infos):
        if info.get("git"):
            groups.setdefault(info["git"]["common_dir"], []).append(d)
    return groups


def validate_setup_request(req: dict, host_id: str) -> tuple[str, list[str], str] | str:
    op, dirs, prog = req.get("op"), req.get("dirs"), req.get("program")
    for bad, msg in (
        (not is_v1(req.get("version")), f"不支持的协议版本：{req.get('version')!r}（仅支持 {PROTOCOL_VERSION}）"),
        (req.get("id") != host_id, f"宿主标识不匹配：期望 {host_id!r}，收到 {req.get('id')!r}"),
        (op not in ("plan", "install", "check", "remove_plan", "remove"), f"不支持的 setup 操作：{op!r}"),
        (req.get("scope") not in SCOPES, f"{host_id} 仅支持 project 范围，不支持 scope={req.get('scope')!r}"),
        (not isinstance(dirs, list) or any(not isinstance(d, str) or not os.path.isabs(d) for d in dirs), "dirs 必须为绝对路径字符串数组"),
        (not isinstance(prog, str) or not os.path.isabs(prog) or not os.path.isfile(prog), f"program 必须指向存在的适配器绝对路径：{prog!r}"),
    ):
        if bad:
            return msg
    return op, dirs, prog


def retained_msg(info: dict, past: bool) -> str:
    return f"{'已保留' if past else '将保留'}（不删除）：{info['reason']}" + (f"；{info['fix']}" if info.get("fix") else "")


def plan_item(workdir: str, info: dict, op: str, needs_excl: bool = False) -> dict:
    st = info["state"]
    if op == "plan":
        if st == "installed":
            return setup_item(workdir, not needs_excl, needs_excl, f"将补齐公共 {EXCLUDE_LINE} 忽略块" if needs_excl else "已安装且归属与路径一致")
        return setup_item(workdir, False, True, f"将更新 {CONFIG_FILE_REL}（旧路径 {info['old_program']}）" if st == "drifted" else f"将写入 {CONFIG_FILE_REL}")
    if op == "check":
        if st == "installed":
            return setup_item(workdir, not needs_excl, False, f"{CONFIG_FILE_REL} 未被 Git 忽略，请运行 aigit setup 补齐公共 info/exclude" if needs_excl else "已安装且归属与配置完整")
        return setup_item(workdir, False, False, f"配置指向旧路径 {info['old_program']}" if st == "drifted" else f"未安装 {CONFIG_FILE_REL}")
    if st in ("installed", "drifted"):
        return setup_item(workdir, True, True, f"将移除 {CONFIG_FILE_REL}")
    if st in ("missing_dir", "absent"):
        return setup_item(workdir, False, False, "目录不存在，无需移除" if st == "missing_dir" else "未安装，无需移除")
    return setup_item(workdir, False, False, retained_msg(info, past=False))


def apply_install_one(workdir: str, info: dict, host_id: str, program: str, payload: bytes, digest: str) -> dict:
    st, git_info = info["state"], info["git"]
    ev_path, cfg_path = Path(git_info["evidence_path"]), Path(workdir) / CONFIG_FILE_REL
    ev_bytes = evidence_payload(git_info, host_id, program, digest)
    if st == "absent":
        had_valid_ev = info["ev"]["state"] == "valid"
        atomic_write_bytes(ev_path, ev_bytes)
        try:
            atomic_write_bytes(cfg_path, payload, create_only=True)
        except Exception:
            if not had_valid_ev:
                unlink_regular_if_exists(str(ev_path))
            raise
        return setup_item(workdir, True, True, f"已安装 {CONFIG_FILE_REL}")
    recheck = inspect_dir(workdir, host_id, program)
    if recheck["state"] != "drifted":
        raise OSError(f"{workdir} 状态在更新前发生变化：{recheck.get('reason', recheck['state'])}")
    atomic_write_bytes(cfg_path, payload)
    atomic_write_bytes(ev_path, ev_bytes)
    return setup_item(workdir, True, True, f"已更新 {CONFIG_FILE_REL}")


def apply_remove_one(workdir: str, info: dict, host_id: str, program: str) -> dict:
    st = info["state"]
    if st in ("installed", "drifted"):
        recheck = inspect_dir(workdir, host_id, program)
        if recheck["state"] not in ("installed", "drifted"):
            return setup_item(workdir, False, False, retained_msg(recheck, past=True))
        unlink_regular_if_exists(os.path.join(workdir, CONFIG_FILE_REL))
        cfg_dir = Path(workdir) / CONFIG_DIR_REL
        if is_real_dir(cfg_dir):
            with contextlib.suppress(OSError):
                cfg_dir.rmdir()
        unlink_regular_if_exists(info["git"]["evidence_path"])
        return setup_item(workdir, False, True, f"已移除 {CONFIG_FILE_REL}")
    if st in ("absent", "tampered", "conflict") and info.get("ev", {}).get("state") == "valid":
        unlink_regular_if_exists(info["ev"]["path"])
    if st in ("missing_dir", "absent"):
        return setup_item(workdir, False, False, "目录不存在，无需移除" if st == "missing_dir" else "未安装，无需移除")
    return setup_item(workdir, False, False, retained_msg(info, past=True))


def apply_install(dirs: list[str], infos: list[dict], exclude_plans: dict[str, dict], host_id: str, program: str) -> list[dict]:
    added_excl: dict[str, tuple[Path, bool]] = {}
    written_repos: set[str] = set()
    try:
        for common_dir, rdirs in group_by_repo(dirs, infos).items():
            ep = exclude_plans[common_dir]
            if not ep["want_add"]:
                continue
            ep, added = commit_demo_exclude_add(common_dir, rdirs, host_id, ep)
            exclude_plans[common_dir] = ep
            if added is not None:
                added_excl[common_dir] = added
        payload = native_config(host_id, program)[1]
        digest, items, done = sha256_digest(payload), [], set()
        for workdir, info in zip(dirs, infos):
            canon, common_dir = norm_real(workdir), info["git"]["common_dir"]
            if info["state"] == "installed" or canon in done:
                repaired = canon not in done and info["state"] == "installed" and common_dir in added_excl and exclude_plans[common_dir]["dir_needs"].get(canon, False)
                done.add(canon)
                items.append(setup_item(workdir, True, repaired, f"已补齐公共 {EXCLUDE_LINE} 忽略块" if repaired else "已安装，无需改动"))
            else:
                items.append(apply_install_one(workdir, info, host_id, program, payload, digest))
                done.add(canon)
                written_repos.add(common_dir)
        return items
    except Exception:
        for common_dir, (ex_path, existed) in added_excl.items():
            if common_dir not in written_repos:
                rollback_demo_exclude(common_dir, ex_path, existed)
        raise


def apply_remove(dirs: list[str], infos: list[dict], host_id: str, program: str) -> tuple[list[dict], list[str]]:
    items, done = [], set()
    for workdir, info in zip(dirs, infos):
        canon = norm_real(workdir)
        items.append(setup_item(workdir, False, False, "已处理，无需重复移除") if canon in done else apply_remove_one(workdir, info, host_id, program))
        done.add(canon)
    notes: list[str] = []
    for common_dir, rdirs in group_by_repo(dirs, infos).items():
        if (note := commit_demo_exclude_remove(common_dir, rdirs[0])):
            notes.append(note)
    return items, notes


def cmd_setup(args: list[str], host_id: str) -> int:
    fail = lambda msg: setup_reply(host_id, False, msg, [])
    if args:
        return fail("setup 子命令不接受额外参数")
    req, err = read_stdin_json()
    if err or req is None:
        return fail(err or "无效请求")
    if isinstance(validated := validate_setup_request(req, host_id), str):
        return fail(validated)
    op, dirs, program = validated
    infos, exclude_plans = [inspect_dir(d, host_id, program) for d in dirs], {}
    if op in ("plan", "install", "check"):
        fmt = lambda pre, info: f"{pre}{info['reason']}" + (f"；{info['fix']}" if info.get("fix") else "")
        problems = [fmt(f"{d}：", info) for d, info in zip(dirs, infos) if info["state"] in BLOCKING_SETUP_STATES]
        if not problems:
            for c, rdirs in group_by_repo(dirs, infos).items():
                ep = plan_repo_exclude(c, rdirs, host_id)
                problems.append(fmt("", ep)) if not ep["ok"] else exclude_plans.__setitem__(c, ep)
        if problems:
            return fail("；".join(problems))
    if op in ("plan", "check"):
        items = [plan_item(d, info, op, exclude_plans[info["git"]["common_dir"]]["dir_needs"].get(norm_real(d), False)) for d, info in zip(dirs, infos)]
        return setup_reply(host_id, True, f"{op} 完成（{len(items)} 个目录）", items)
    retained = sum(1 for info in infos if info["state"] not in ("installed", "drifted", "absent", "missing_dir"))
    if op == "remove_plan":
        items = [plan_item(d, info, op) for d, info in zip(dirs, infos)]
        would_rm = {norm_real(d) for d, info in zip(dirs, infos) if info["state"] in ("installed", "drifted")}
        notes = [rp["note"] for c, rd in group_by_repo(dirs, infos).items() if (rp := plan_remove_exclude(c, rd[0], would_rm))["note"]]
        label, ret_verb = "remove_plan", "保留"
    else:
        try:
            items, notes = (apply_install(dirs, infos, exclude_plans, host_id, program), []) if op == "install" else apply_remove(dirs, infos, host_id, program)
        except OSError as exc:
            return fail(f"执行 {op} 失败：{exc}")
        label, ret_verb = ("安装", "") if op == "install" else ("移除", "已保留")
    extra = (f"；{ret_verb} {retained} 个无归属或异常目录" if ret_verb and retained else "") + (f"；{'；'.join(notes)}" if notes else "")
    return setup_reply(host_id, True, f"{label}完成（{len(items)} 个目录{extra}）", items)
