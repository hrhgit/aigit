from __future__ import annotations
"""Cross-platform `info/exclude` lock, cross-worktree planning, and atomic block updates."""

import contextlib
import errno
import os
import stat
import tempfile
import time
from pathlib import Path

from .common import (
    CONFIG_DIR_REL,
    CONFIG_FILE_REL,
    EXCLUDE_END,
    EXCLUDE_LINE,
    EXCLUDE_START,
    MAX_SCAN_FILES,
    atomic_write_bytes,
    git_ls_paths,
    inspect_evidence,
    is_real_dir,
    norm_real,
    read_regular_bytes,
    resolve_worktree_git,
    run_git,
    same_path,
    sha256_digest,
    unlink_regular_if_exists,
)

EXCLUDE_LOCK_NAME = "aigit-info-exclude.lock"
EXCLUDE_LOCK_TIMEOUT = 3.0
MAX_EXCLUDE_RETRIES = 8
_PAUSED_POINTS: set[str] = set()


def excl_err(reason: str, fix: str = "") -> dict:
    return {"ok": False, "reason": reason, "fix": fix}


def check_ci_error_or_neg(wt: str, ci: dict, host_id: str, allow_gitignore_neg: bool = False) -> dict | None:
    if ci["kind"] == "error":
        return excl_err(f"无法检查 {wt} 的 Git 忽略状态：{ci['reason']}")
    if ci["kind"] == "negated" and not (allow_gitignore_neg and os.path.basename(ci["source"]) == ".gitignore"):
        return excl_err(
            f"{wt} 中 {CONFIG_FILE_REL} 被否定规则取消忽略，拒绝覆盖或绕过（{ci['source']}:{ci['line']}：{ci['pattern']}）",
            f"请先调整 {ci['source']} 中的否定规则，再运行 `aigit setup --host {host_id}`",
        )
    return None


def exclude_test_pause(point: str) -> None:
    spec = os.environ.get("AIGIT_DEMO_EXCLUDE_TEST_PAUSE", "")
    if not spec:
        return
    target = next(
        (p for item in spec.split(",") if ":" in item for n, p in [item.split(":", 1)] if n.strip() == point and p),
        "",
    )
    if not target or (key := f"{point}:{target}") in _PAUSED_POINTS:
        return
    _PAUSED_POINTS.add(key)
    os.makedirs(target, exist_ok=True)
    atomic_write_bytes(Path(target) / "reached", b"1\n")
    go, deadline = os.path.join(target, "go"), time.monotonic() + 30.0
    while not os.path.exists(go) and time.monotonic() < deadline:
        time.sleep(0.005)


def _lock_fd_nb(fd: int, unlock: bool = False) -> bool:
    if os.name == "nt":
        import ctypes
        import msvcrt

        class _Ov(ctypes.Structure):
            _fields_ = [
                ("a", ctypes.c_void_p), ("b", ctypes.c_void_p),
                ("c", ctypes.c_uint32), ("d", ctypes.c_uint32), ("e", ctypes.c_void_p),
            ]

        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        h = ctypes.c_void_p(msvcrt.get_osfhandle(fd))
        ov = _Ov()
        ok = (
            k32.UnlockFileEx(h, 0, 0xFFFFFFFF, 0xFFFFFFFF, ctypes.byref(ov))
            if unlock
            else k32.LockFileEx(h, 3, 0, 0xFFFFFFFF, 0xFFFFFFFF, ctypes.byref(ov))
        )
        if ok or unlock:
            return True
        if (err := ctypes.get_last_error()) == 33:
            return False
        raise ctypes.WinError(err)

    import fcntl

    try:
        fcntl.flock(fd, fcntl.LOCK_UN if unlock else (fcntl.LOCK_EX | fcntl.LOCK_NB))
        return True
    except OSError as err:
        if not unlock and err.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EACCES):
            return False
        raise


@contextlib.contextmanager
def acquire_exclude_lock(common_dir: str, timeout: float = EXCLUDE_LOCK_TIMEOUT):
    lock_path = os.path.join(os.path.realpath(common_dir), EXCLUDE_LOCK_NAME)
    deadline = time.monotonic() + timeout
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
    fd = -1
    while True:
        try:
            if stat.S_ISLNK(os.lstat(lock_path).st_mode):
                raise OSError(f"锁路径不能是符号链接：{lock_path}")
        except FileNotFoundError:
            pass
        try:
            fd = os.open(lock_path, flags, 0o600)
        except OSError as err:
            if err.errno == getattr(errno, "ELOOP", -1):
                raise OSError(f"锁路径不能是符号链接：{lock_path}") from err
            raise
        try:
            fst = os.fstat(fd)
            if not stat.S_ISREG(fst.st_mode):
                raise OSError(f"锁路径不是普通文件：{lock_path}")
            if _lock_fd_nb(fd):
                try:
                    lst = os.lstat(lock_path)
                    same = not stat.S_ISLNK(lst.st_mode) and (fst.st_dev, fst.st_ino) == (lst.st_dev, lst.st_ino)
                except FileNotFoundError:
                    same = False
                if same:
                    break
                _lock_fd_nb(fd, unlock=True)
        except Exception:
            os.close(fd)
            raise
        os.close(fd)
        fd = -1
        if time.monotonic() >= deadline:
            raise OSError(f"等待 {lock_path} 锁超时，另一处 info/exclude 写入仍在进行，请稍后重试")
        time.sleep(0.005)
    try:
        yield lock_path
    finally:
        with contextlib.suppress(OSError):
            _lock_fd_nb(fd, unlock=True)
        os.close(fd)


def inspect_exclude(common_dir: str) -> dict:
    info_dir, ex_path = os.path.join(common_dir, "info"), os.path.join(common_dir, "info", "exclude")
    ex = {
        "path": ex_path, "existing": "", "exists": False, "has_block": False,
        "malformed": False, "unusable": False, "reason": "", "before": [], "after": [], "block_lines": set(),
    }
    if os.path.lexists(info_dir) and not is_real_dir(info_dir):
        return {**ex, "unusable": True, "reason": f"{info_dir} 是符号链接或非普通目录"}
    if not os.path.lexists(ex_path):
        return ex
    ex["exists"] = True
    raw, err = read_regular_bytes(ex_path)
    if err is not None or raw is None:
        return {**ex, "unusable": True, "reason": f"{ex_path} 不可安全读写（{err}）"}
    try:
        content = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        return {**ex, "unusable": True, "reason": f"{ex_path} 不是合法 UTF-8 文本：{exc}"}
    ex["existing"], lines = content, content.splitlines()
    starts = [i for i, ln in enumerate(lines) if ln.strip() == EXCLUDE_START]
    ends = [i for i, ln in enumerate(lines) if ln.strip() == EXCLUDE_END]
    if not starts and not ends:
        return {**ex, "before": lines}
    if len(starts) == 1 and len(ends) == 1 and starts[0] < ends[0]:
        s, e = starts[0], ends[0]
        if [ln.strip() for ln in lines[s + 1 : e] if ln.strip()] == [EXCLUDE_LINE]:
            return {**ex, "has_block": True, "before": lines[:s], "after": lines[e + 1 :], "block_lines": set(range(s + 2, e + 1))}
        return {**ex, "malformed": True, "reason": f"{ex_path} 中的 {EXCLUDE_START}/{EXCLUDE_END} 块包含未知或被修改的行，拒绝自动改写"}
    return {**ex, "malformed": True, "reason": f"{ex_path} 中存在未闭合或异常的 {EXCLUDE_START}/{EXCLUDE_END} 标记块，拒绝自动改写"}


def rewrite_exclude_text(ex: dict, want_block: bool) -> str:
    if want_block == ex["has_block"]:
        return ex["existing"]
    before, after = list(ex["before"]), list(ex["after"])
    if want_block:
        out = before + ([""] if before and before[-1] != "" else []) + [EXCLUDE_START, EXCLUDE_LINE, EXCLUDE_END, *after]
    else:
        if not after and len(before) >= 2 and before[-1] == "":
            before.pop()
        out = before + after
    return ("\n".join(out) + "\n") if out else ""


def list_git_worktrees(workdir: str) -> list[str] | None:
    res = run_git(workdir, ["worktree", "list", "--porcelain", "-z"])
    sep, rec_sep = ("\0\0", "\0") if (res and res.returncode == 0) else ("\n\n", "\n")
    if not (res and res.returncode == 0):
        res = run_git(workdir, ["worktree", "list", "--porcelain"])
        if not (res and res.returncode == 0):
            return None
    text = res.stdout if sep == "\0\0" else res.stdout.replace("\r\n", "\n")
    wts = []
    for block in text.split(sep):
        recs = block.split(rec_sep)
        wt = next((r[9:] for r in recs if r.startswith("worktree ")), "")
        if wt and "bare" not in recs and os.path.isdir(wt):
            wts.append(wt)
    return wts or None


def query_check_ignore(
    wt: str,
    rel_path: str,
    extra_env: dict[str, str] | None = None,
    git_cfg: list[str] | None = None,
) -> dict:
    res = run_git(
        wt, [*(git_cfg or []), "check-ignore", "--no-index", "-v", "-z", "--stdin"],
        inp=rel_path + "\0", extra_env=extra_env,
    )
    if res is None or res.returncode not in (0, 1):
        return {"kind": "error", "reason": (res.stderr.strip() if res and res.stderr else "git check-ignore 执行失败")}
    if res.returncode == 1 or not res.stdout:
        return {"kind": "none"}
    parts = res.stdout.split("\0")
    if len(parts) < 4 or not parts[1].isdigit():
        return {"kind": "error", "reason": f"git check-ignore 输出格式异常：{res.stdout!r}"}
    return {"kind": "negated" if parts[2].startswith("!") else "ignored", "source": parts[0], "line": int(parts[1]), "pattern": parts[2]}


def is_our_block_match(ci: dict, wt: str, ex: dict) -> bool:
    return ex["has_block"] and ci.get("kind") == "ignored" and ci.get("line") in ex["block_lines"] and same_path(wt, ci["source"], ex["path"])


def query_check_ignore_without_block(wt: str, rel_path: str, ex: dict, cur: dict | None = None) -> dict:
    ci = cur if cur is not None else query_check_ignore(wt, rel_path)
    if ci["kind"] == "error" or not is_our_block_match(ci, wt, ex):
        return ci
    git_cfg: list[str] = []
    for key, flag in (("core.excludesFile", "--path"), ("core.ignoreCase", "--bool")):
        cfg_res = run_git(wt, ["config", flag, "--get", key])
        if cfg_res is not None and cfg_res.returncode == 0:
            git_cfg.extend(["-c", f"{key}={cfg_res.stdout.rstrip(chr(13) + chr(10))}"])
    with tempfile.TemporaryDirectory(prefix="aigit-demo-ci-") as tmp_gd:
        for sub in ("info", "objects", "refs"):
            os.makedirs(os.path.join(tmp_gd, sub), exist_ok=True)
        Path(tmp_gd, "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
        Path(tmp_gd, "info", "exclude").write_text(rewrite_exclude_text(ex, want_block=False), encoding="utf-8")
        return query_check_ignore(wt, rel_path, extra_env={"GIT_DIR": tmp_gd, "GIT_WORK_TREE": wt}, git_cfg=git_cfg)


def is_valid_owned_in_wt(wt: str, host_id: str) -> bool:
    if not is_real_dir(os.path.join(wt, CONFIG_DIR_REL)):
        return False
    wt_git, _ = resolve_worktree_git(wt)
    if wt_git is None:
        return False
    ev, (raw, err) = inspect_evidence(wt_git, host_id), read_regular_bytes(os.path.join(wt, CONFIG_FILE_REL))
    return ev["state"] == "valid" and err is None and raw is not None and sha256_digest(raw) == ev["digest"]


def check_cross_worktree_conflicts(wts: list[str], target_keys: set[str], ex: dict, want_add: bool, host_id: str) -> dict | None:
    rerun = f"再运行 `aigit setup --host {host_id}`"
    for wt in wts:
        tracked = git_ls_paths(wt, [])
        if tracked is None:
            return excl_err(f"无法检查工作树 {wt} 的 Git 跟踪状态")
        if tracked:
            return excl_err(
                f"工作树 {wt} 已跟踪同名路径 {', '.join(tracked)}，拒绝向公共 {ex['path']} 写入 {EXCLUDE_LINE}",
                f"请先在 {wt} 取消跟踪或移走同名路径，{rerun}",
            )
        if not want_add:
            continue
        if norm_real(wt) not in target_keys:
            if (err := check_ci_error_or_neg(wt, query_check_ignore(wt, CONFIG_FILE_REL), host_id, allow_gitignore_neg=True)):
                return err
        cfg_dir, cfg_file = os.path.join(wt, CONFIG_DIR_REL), os.path.join(wt, CONFIG_FILE_REL)
        if os.path.islink(cfg_dir) or not os.path.lexists(cfg_file) or is_valid_owned_in_wt(wt, host_id):
            continue
        vis = git_ls_paths(wt, ["-o", "--exclude-standard"])
        if vis is None:
            return excl_err(f"无法检查工作树 {wt} 中 {CONFIG_FILE_REL} 的 Git 可见性")
        if vis:
            return excl_err(
                f"工作树 {wt} 存在当前对 Git 可见的未归属路径 {', '.join(vis)}，向公共 {ex['path']} 写入 {EXCLUDE_LINE} 会掩盖用户文件",
                f"请先处理或移走 {wt} 中的 {CONFIG_FILE_REL}，{rerun}",
            )
    return None


def plan_repo_exclude(common_dir: str, repo_dirs: list[str], host_id: str) -> dict:
    ex = inspect_exclude(common_dir)
    if ex["malformed"]:
        return excl_err(ex["reason"], f"请检查并修复 {ex['path']} 中的标记块后重试")
    dir_needs, any_uses_block = {}, False
    for d in repo_dirs:
        key = norm_real(d)
        if key in dir_needs:
            continue
        ci = query_check_ignore(d, CONFIG_FILE_REL)
        if (err := check_ci_error_or_neg(d, ci, host_id)):
            return err
        if is_our_block_match(ci, d, ex):
            if (err := check_ci_error_or_neg(d, query_check_ignore_without_block(d, CONFIG_FILE_REL, ex, cur=ci), host_id)):
                return err
            any_uses_block, dir_needs[key] = True, False
        else:
            dir_needs[key] = ci["kind"] != "ignored"
    any_needs = any(dir_needs.values())
    if not any_needs and not any_uses_block:
        return {"ok": True, "ex": ex, "want_add": False, "dir_needs": dir_needs}
    if ex["unusable"]:
        return excl_err(ex["reason"], f"请先修复 {ex['path']} 为普通文件后重试")
    if ex["has_block"] and any_needs:
        return excl_err(f"{ex['path']} 中的忽略块未能覆盖 {CONFIG_FILE_REL}")
    wts = list_git_worktrees(repo_dirs[0])
    if wts is None:
        return excl_err(f"无法列出仓库所有工作树，拒绝修改公共 {ex['path']}")
    want_add = any_needs and not ex["has_block"]
    conflict = check_cross_worktree_conflicts(wts, set(dir_needs.keys()), ex, want_add, host_id)
    return conflict if conflict is not None else {"ok": True, "ex": ex, "want_add": want_add, "dir_needs": dir_needs}


def plan_remove_exclude(common_dir: str, anchor_wt: str, would_remove_keys: set[str]) -> dict:
    ex = inspect_exclude(common_dir)
    if ex["unusable"] or ex["malformed"]:
        return {"action": "keep", "ex": ex, "note": f"保留 {ex['path']} 不变（{ex['reason']}）"}
    if not ex["has_block"]:
        return {"action": "noop", "ex": ex, "note": None}
    wts = list_git_worktrees(anchor_wt)
    if wts is None:
        return {"action": "keep", "ex": ex, "note": f"保留共享 {ex['path']} 忽略块（无法列出仓库工作树）"}
    protected: list[str] = []
    for wt in wts:
        if norm_real(wt) in would_remove_keys or os.path.islink(os.path.join(wt, CONFIG_DIR_REL)) or not os.path.lexists(os.path.join(wt, CONFIG_FILE_REL)):
            continue
        untracked = git_ls_paths(wt, ["-o"])
        if untracked is None or len(untracked) > MAX_SCAN_FILES:
            protected.append(f"{wt}:{CONFIG_FILE_REL}（{'无法检查' if untracked is None else f'超过 {MAX_SCAN_FILES} 个文件'}）")
            continue
        for rel_p in untracked:
            cur = query_check_ignore(wt, rel_p)
            if cur["kind"] == "error" or (is_our_block_match(cur, wt, ex) and query_check_ignore_without_block(wt, rel_p, ex, cur=cur)["kind"] != "ignored"):
                protected.append(f"{wt}:{rel_p}" + ("（无法检查忽略）" if cur["kind"] == "error" else ""))
                break
    if protected:
        shown = "、".join(protected[:5]) + (f" 等 {len(protected)} 处" if len(protected) > 5 else "")
        return {"action": "keep", "ex": ex, "note": f"保留共享 {ex['path']} 忽略块，避免暴露未跟踪文件：{shown}"}
    return {"action": "drop", "ex": ex, "note": None}


def commit_demo_exclude_add(common_dir: str, rdirs: list[str], host_id: str, ep: dict) -> tuple[dict, tuple[Path, bool] | None]:
    for attempt in range(MAX_EXCLUDE_RETRIES):
        if attempt > 0:
            ep = plan_repo_exclude(common_dir, rdirs, host_id)
            if not ep["ok"]:
                raise OSError(ep["reason"])
            if not ep["want_add"]:
                return ep, None
        exclude_test_pause("after_plan")
        with acquire_exclude_lock(common_dir):
            exclude_test_pause("in_lock")
            cur_ex = inspect_exclude(common_dir)
            if cur_ex["unusable"] or cur_ex["malformed"]:
                raise OSError(cur_ex["reason"])
            if cur_ex["has_block"]:
                return ep, None
            if cur_ex["exists"] != ep["ex"]["exists"] or cur_ex["existing"] != ep["ex"]["existing"]:
                continue
            ex_path = Path(cur_ex["path"])
            atomic_write_bytes(ex_path, rewrite_exclude_text(cur_ex, want_block=True).encode("utf-8"))
            return ep, (ex_path, cur_ex["exists"])
    raise OSError(f"更新 {os.path.join(common_dir, 'info', 'exclude')} 时持续发生并发修改，请稍后重试")


def commit_demo_exclude_remove(common_dir: str, anchor_wt: str) -> str | None:
    for _ in range(MAX_EXCLUDE_RETRIES):
        rplan = plan_remove_exclude(common_dir, anchor_wt, set())
        if rplan["action"] != "drop":
            return rplan["note"]
        exclude_test_pause("after_plan")
        with acquire_exclude_lock(common_dir):
            exclude_test_pause("in_lock")
            cur_ex = inspect_exclude(common_dir)
            if cur_ex["unusable"] or cur_ex["malformed"]:
                return f"保留 {cur_ex['path']} 不变（{cur_ex['reason']}）"
            if not cur_ex["has_block"]:
                return None
            if cur_ex["existing"] != rplan["ex"]["existing"]:
                continue
            new_text = rewrite_exclude_text(cur_ex, want_block=False)
            if new_text != cur_ex["existing"]:
                atomic_write_bytes(Path(cur_ex["path"]), new_text.encode("utf-8"))
            return rplan["note"]
    raise OSError(f"更新 {os.path.join(common_dir, 'info', 'exclude')} 时持续发生并发修改，请稍后重试")


def rollback_demo_exclude(common_dir: str, ex_path: Path, existed: bool) -> None:
    with contextlib.suppress(OSError):
        with acquire_exclude_lock(common_dir):
            cur_ex = inspect_exclude(common_dir)
            if not cur_ex["unusable"] and not cur_ex["malformed"] and cur_ex["has_block"]:
                reverted = rewrite_exclude_text(cur_ex, want_block=False)
                if existed or reverted:
                    atomic_write_bytes(ex_path, reverted.encode("utf-8"))
                else:
                    unlink_regular_if_exists(str(ex_path))
