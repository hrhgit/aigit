from __future__ import annotations
"""Shared constants, filesystem/atomic I/O, Git discovery, and ownership evidence helpers."""

import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

PROTOCOL_VERSION = 1
MANAGED_BY = "aigit-agent-demo"
CONFIG_DIR_REL, CONFIG_FILE_REL = ".demo-host", ".demo-host/aigit-agent.json"
EVIDENCE_FORMAT, EVIDENCE_FILE_NAME = 1, "aigit-agent-demo-owned.json"
EVIDENCE_KEYS = frozenset({
    "format", "managed_by", "host", "worktree", "git_dir", "path", "kind", "program", "digest",
})
SHA256_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
MAX_EVIDENCE_BYTES, MAX_SCAN_FILES = 65536, 200
EXCLUDE_LINE = "/.demo-host/aigit-agent.json"
EXCLUDE_START, EXCLUDE_END = "# aigit-agent-demo start", "# aigit-agent-demo end"
BLOCKING_SETUP_STATES = frozenset({
    "missing_dir", "not_git_worktree", "conflict", "unowned_legacy", "tampered", "evidence_corrupt",
})
SCOPES = ["project"]
WAKE_CAPS = {"can_wake": False, "checks_idle": False}
BUNDLED_HOSTS = {"claude", "codex", "agy", "dsh"}
HOST_ID_RE = re.compile(r"^[a-z][a-z0-9-]{0,47}$")
GIT_LOC_VARS = {
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_PREFIX",
}
CONFIG_HOOKS = (
    "session_start", "session_end", "turn_start", "before_model",
    "before_tool", "after_tool", "turn_end",
)


def is_v1(val) -> bool:
    return isinstance(val, int) and not isinstance(val, bool) and val == PROTOCOL_VERSION


def eprint(msg: str, code: int = 1) -> int:
    sys.stderr.write(f"aigit-agent-demo: {msg}\n")
    return code


def write_json_line(stream, obj: dict) -> None:
    stream.write(json.dumps(obj, ensure_ascii=False, separators=(",", ":")) + "\n")
    stream.flush()


def read_stdin_json() -> tuple[dict | None, str | None]:
    try:
        data = json.loads(sys.stdin.read())
    except json.JSONDecodeError as err:
        return None, f"标准输入不是合法 JSON：{err}"
    return (data, None) if isinstance(data, dict) else (None, "标准输入必须是 JSON 对象")


def opt_str(obj: dict, *keys: str) -> str | None:
    for key in keys:
        val = obj.get(key)
        if isinstance(val, str) and val.strip():
            return val.strip()
    return None


def norm_real(path: str | Path) -> str:
    return os.path.normcase(os.path.realpath(path))


def same_path(base: str, source: str, target: str) -> bool:
    return norm_real(source if os.path.isabs(source) else os.path.join(base, source)) == norm_real(target)


def is_real_dir(path: str | Path) -> bool:
    try:
        st = os.lstat(path)
    except OSError:
        return False
    return not stat.S_ISLNK(st.st_mode) and stat.S_ISDIR(st.st_mode)


def run_git(
    cwd: str,
    args: list[str],
    inp: str | None = None,
    extra_env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess | None:
    env = {k: v for k, v in os.environ.items() if k not in GIT_LOC_VARS}
    if extra_env:
        env.update(extra_env)
    try:
        return subprocess.run(
            ["git", "--no-optional-locks", *args], cwd=cwd, env=env, input=inp,
            capture_output=True, text=True, encoding="utf-8", timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        return None


def sha256_digest(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()


def no_dup_pairs(pairs: list[tuple[str, object]]) -> dict:
    out: dict = {}
    for k, v in pairs:
        if k in out:
            raise ValueError(f"重复键：{k}")
        out[k] = v
    return out


def native_config(host_id: str, program: str) -> tuple[dict, bytes]:
    cfg = {
        "managed_by": MANAGED_BY, "schema_version": 1, "host": host_id, "program": program,
        "hooks": {name: [program, "hook", name] for name in CONFIG_HOOKS},
        "wake": {"command": [program, "wake"], **WAKE_CAPS},
    }
    return cfg, (json.dumps(cfg, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def read_regular_bytes(path: str | Path, max_bytes: int | None = None) -> tuple[bytes | None, str | None]:
    try:
        st = os.lstat(path)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            return None, "不是普通文件（可能是符号链接或目录）"
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(str(path), flags), "rb") as fh:
            if not stat.S_ISREG(os.fstat(fh.fileno()).st_mode):
                return None, "不是普通文件"
            data = fh.read(max_bytes + 1) if max_bytes is not None else fh.read()
            return (
                (None, f"文件大小超过上限（{max_bytes} 字节）")
                if (max_bytes is not None and len(data) > max_bytes)
                else (data, None)
            )
    except OSError as err:
        return None, str(err)


def atomic_write_bytes(path: Path, data: bytes, create_only: bool = False) -> None:
    if not os.path.lexists(path.parent):
        path.parent.mkdir(parents=True, exist_ok=True)
    elif not is_real_dir(path.parent):
        raise OSError(f"{path.parent} 是符号链接或非普通目录")
    fd, tmp_name = tempfile.mkstemp(prefix=".aigit-demo-", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
        if create_only:
            try:
                os.link(tmp_name, str(path))
                os.unlink(tmp_name)
                return
            except OSError as err:
                if isinstance(err, FileExistsError) or os.path.lexists(path):
                    raise FileExistsError(f"{path} 已存在") from err
        if os.path.islink(path):
            raise OSError(f"{path} 是符号链接，拒绝覆盖")
        os.replace(tmp_name, str(path))
    except Exception:
        if os.path.lexists(tmp_name):
            os.unlink(tmp_name)
        raise


def unlink_regular_if_exists(path_str: str) -> None:
    if not os.path.islink(path_str) and os.path.isfile(path_str):
        os.unlink(path_str)


def git_ls_paths(wt: str, args: list[str]) -> list[str] | None:
    res = run_git(wt, ["ls-files", *args, "-z", "--", CONFIG_FILE_REL])
    return None if (res is None or res.returncode != 0) else [p for p in res.stdout.split("\0") if p]


def resolve_worktree_git(workdir: str) -> tuple[dict | None, str | None]:
    dot_git = os.path.join(workdir, ".git")
    if os.path.islink(dot_git):
        return None, f"{dot_git} 是符号链接，拒绝信任该工作树 git 目录"
    res = run_git(workdir, ["rev-parse", "--git-dir", "--git-common-dir", "--show-toplevel"])
    lines = res.stdout.splitlines() if (res and res.returncode == 0) else []
    if len(lines) != 3 or not all(lines):
        return None, f"{workdir} 不是有效的 Git 工作树"
    raw_gd, raw_common, raw_top = lines
    gd_path = raw_gd if os.path.isabs(raw_gd) else os.path.join(workdir, raw_gd)
    common_path = raw_common if os.path.isabs(raw_common) else os.path.join(workdir, raw_common)
    canon_wt = os.path.realpath(workdir)
    if os.path.normcase(os.path.realpath(raw_top)) != os.path.normcase(canon_wt):
        return None, f"{workdir} 不是 Git 工作树根目录（根为 {raw_top}）"
    if not is_real_dir(gd_path):
        return None, f"工作树 git 目录无效：{gd_path}"
    canon_gd = os.path.realpath(gd_path)
    return {
        "worktree": canon_wt,
        "git_dir": canon_gd,
        "common_dir": os.path.realpath(common_path),
        "evidence_path": os.path.join(canon_gd, EVIDENCE_FILE_NAME),
    }, None


def evidence_payload(git_info: dict, host_id: str, program: str, digest: str) -> bytes:
    obj = {
        "format": EVIDENCE_FORMAT, "managed_by": MANAGED_BY, "host": host_id,
        "worktree": git_info["worktree"], "git_dir": git_info["git_dir"],
        "path": CONFIG_FILE_REL, "kind": "file", "program": program, "digest": digest,
    }
    return (json.dumps(obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def inspect_evidence(git_info: dict, host_id: str) -> dict:
    ev_path = git_info["evidence_path"]
    if not os.path.lexists(ev_path):
        return {"state": "none", "path": ev_path}
    bad = lambda msg: {"state": "corrupt", "path": ev_path, "reason": f"归属证据 {ev_path} {msg}"}
    raw, err = read_regular_bytes(ev_path, max_bytes=MAX_EVIDENCE_BYTES)
    if err is not None or raw is None:
        return bad(f"不可用：{err}")
    try:
        ev = json.loads(raw.decode("utf-8"), object_pairs_hook=no_dup_pairs)
    except (UnicodeDecodeError, ValueError) as exc:
        return bad(f"JSON 损坏：{exc}")
    if not isinstance(ev, dict) or set(ev.keys()) != EVIDENCE_KEYS or not is_v1(ev.get("format")):
        return bad("字段不完整、被篡改或格式版本不支持")
    if ev["managed_by"] != MANAGED_BY or ev["path"] != CONFIG_FILE_REL or ev["kind"] != "file" or ev["host"] != host_id:
        return bad(f"声明或宿主 {ev['host']!r} 与当前 {host_id!r} 不符")
    ev_wt, ev_gd, ev_prog, ev_dig = ev["worktree"], ev["git_dir"], ev["program"], ev["digest"]
    if not all(isinstance(v, str) and os.path.isabs(v) for v in (ev_wt, ev_gd, ev_prog)):
        return bad("路径字段无效")
    if any(os.path.normcase(os.path.normpath(a)) != os.path.normcase(b) for a, b in ((ev_wt, git_info["worktree"]), (ev_gd, git_info["git_dir"]))):
        return bad("未绑定到当前工作树或 git 目录")
    if not isinstance(ev_dig, str) or not SHA256_RE.match(ev_dig) or ev_dig != sha256_digest(native_config(host_id, ev_prog)[1]):
        return bad("摘要与原生配置模板不符（疑似损坏或篡改）")
    return {"state": "valid", "path": ev_path, "program": ev_prog, "digest": ev_dig}
