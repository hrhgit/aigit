#!/usr/bin/env python3
"""Shared non-runtime test helpers and mock base script for `demo-host` tests.

Not imported by `aigit-agent-demo` at runtime; tests deploy `aigit-agent-demo`
together with its sibling `demo_host/` package via `copy_demo_adapter`.
"""

import json
import os
import shutil
import stat
import subprocess
from pathlib import Path

DIR = Path(__file__).resolve().parent
ADAPTER = DIR / "aigit-agent-demo"
ADAPTER_PKG = DIR / "demo_host"
SMOKE = DIR / "smoke.py"
CONFIG_REL = ".demo-host/aigit-agent.json"
EVIDENCE_NAME = "aigit-agent-demo-owned.json"
EXCLUDE_LINE = "/.demo-host/aigit-agent.json"
EXCLUDE_START, EXCLUDE_END = "# aigit-agent-demo start", "# aigit-agent-demo end"
CLEAN_ENV_KEYS = (
    "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "AIGIT_EXE",
    "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN", "AIGIT_DEMO_DROP_ACK",
    "AIGIT_DEMO_WAKE_OUTCOME", "AIGIT_DEMO_HOST_ID", "GIT_DIR",
    "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX",
)

MOCK_AGENT_SCRIPT = """#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_AGENT_LOG"]
cfg_path = os.environ["MOCK_AGENT_CFG"]
with open(cfg_path, "r", encoding="utf-8") as fh:
    cfg = json.load(fh)

rec = {"argv": sys.argv[1:], "cwd": os.getcwd(), "lines": []}
line1 = sys.stdin.readline()
if line1:
    rec["lines"].append(json.loads(line1))

if cfg.get("error"):
    resp = {"version": 1, "ok": False, "message": cfg["error"]}
    sys.stdout.write(json.dumps(resp, ensure_ascii=False) + "\\n")
    sys.stdout.flush()
    rec["outcome"] = "error"
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(rec, ensure_ascii=False) + "\\n")
    sys.exit(1)

ack = bool(cfg.get("ack", False))
reply = cfg.get("reply", {"kind": "nothing"})
first = {"version": 1, "ok": True, "reply": reply, "ack": ack}
sys.stdout.write(json.dumps(first, ensure_ascii=False) + "\\n")
sys.stdout.flush()

if ack:
    line2 = sys.stdin.readline()
    if line2:
        msg2 = json.loads(line2)
        rec["lines"].append(msg2)
        confirmed = msg2.get("version") == 1 and msg2.get("written") is True
        rec["todo_preserved"] = not confirmed
        second = {"version": 1, "ok": True, "confirmed": confirmed}
        sys.stdout.write(json.dumps(second, ensure_ascii=False) + "\\n")
        sys.stdout.flush()
    else:
        rec["eof_before_ack"] = True
        rec["todo_preserved"] = True

with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(rec, ensure_ascii=False) + "\\n")
sys.exit(0)
"""


def make_env(home: Path, extra: dict | None = None) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in CLEAN_ENV_KEYS}
    env.update(
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"),
        GIT_CONFIG_NOSYSTEM="1",
    )
    if extra:
        env.update(extra)
    return env


def run_cmd(args: list[str], cwd: Path, env: dict, inp: str | None = None, timeout: int = 20) -> subprocess.CompletedProcess:
    return subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=timeout,
    )


def git_run(cwd: Path, env: dict, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    res = run_cmd(["git", *args], cwd, env)
    if check and res.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed in {cwd}: {res.stderr}")
    return res


def git_dir_of(wt: Path, env: dict) -> Path:
    out = run_cmd(["git", "--no-optional-locks", "rev-parse", "--git-dir"], wt, env).stdout.strip()
    p = Path(out)
    return p if p.is_absolute() else (wt / p).resolve()


def common_dir_of(wt: Path, env: dict) -> Path:
    out = run_cmd(["git", "--no-optional-locks", "rev-parse", "--git-common-dir"], wt, env).stdout.strip()
    p = Path(out)
    return p if p.is_absolute() else (wt / p).resolve()


def write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def read_jsonl(path: Path) -> list[dict]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def init_repo(
    root: Path, env: dict, name: str = "repo",
    initial_path: str = "src/a.txt", initial_text: str = "hello\n",
    author: str = "demo-test", email: str = "demo@example.invalid",
) -> Path:
    repo = root / name
    target = repo / initial_path
    target.parent.mkdir(parents=True, exist_ok=True)
    git_run(repo, env, "init", "-q", "-b", "main")
    git_run(repo, env, "config", "user.name", author)
    git_run(repo, env, "config", "user.email", email)
    target.write_text(initial_text, encoding="utf-8")
    git_run(repo, env, "add", ".")
    git_run(repo, env, "commit", "-qm", "init")
    return repo


def add_worktree(repo: Path, dest: Path, branch: str, env: dict) -> Path:
    git_run(repo, env, "worktree", "add", "-q", "-b", branch, str(dest))
    return dest


def init_temp_repo(root: Path, env: dict, wt_name: str = "wt2", branch: str = "wt2") -> tuple[Path, Path]:
    repo = init_repo(root, env)
    return repo, add_worktree(repo, root / wt_name, branch, env)


def setup_mock_agent(tmp: Path, home: Path, cfg: dict) -> tuple[dict, Path, Path]:
    mock_bin = tmp / "mock-aigit-agent"
    log_path = tmp / "mock-agent.jsonl"
    cfg_path = tmp / "mock-agent-cfg.json"
    if log_path.exists():
        log_path.unlink()
    write_exec(mock_bin, MOCK_AGENT_SCRIPT)
    cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
    env = make_env(home, {
        "AIGIT_AGENT_BIN": str(mock_bin),
        "MOCK_AGENT_LOG": str(log_path),
        "MOCK_AGENT_CFG": str(cfg_path),
    })
    return env, mock_bin, log_path


def copy_demo_adapter(dst_dir: Path, name: str = "aigit-agent-demo") -> Path:
    """Copy `aigit-agent-demo` together with its sibling `demo_host/` package."""
    dst_dir.mkdir(parents=True, exist_ok=True)
    dst_bin = dst_dir / name
    shutil.copy2(ADAPTER, dst_bin)
    dst_bin.chmod(0o755)
    dst_pkg = dst_dir / ADAPTER_PKG.name
    if dst_pkg.exists():
        shutil.rmtree(dst_pkg)
    shutil.copytree(ADAPTER_PKG, dst_pkg, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    return dst_bin


def call_setup(req: dict, cwd: Path, env: dict, adapter: Path = ADAPTER, extra_args=()) -> tuple[subprocess.CompletedProcess, dict]:
    res = run_cmd([str(adapter), "setup", *extra_args], cwd, env, json.dumps(req))
    return res, json.loads(res.stdout)
