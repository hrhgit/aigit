"""Shared operations for the Claude Code adapter smoke tests."""

import json
import os
import subprocess
from pathlib import Path


class SmokeError(RuntimeError):
    pass


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise SmokeError(msg)


def run(args: list[str], cwd: Path, env: dict, inp: str | None = None, ok: bool = True):
    res = subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=45,
    )
    if ok and res.returncode != 0:
        raise SmokeError(f"命令失败（exit={res.returncode}）：{' '.join(args)}\nstdout: {res.stdout.strip()}\nstderr: {res.stderr.strip()}")
    return res


def run_json(args: list[str], cwd: Path, env: dict, inp: str | None = None, ok: bool = True) -> dict:
    res = run(args, cwd, env, inp=inp, ok=ok)
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError as err:
        raise SmokeError(f"非 JSON 输出（{' '.join(args)}）：{err}\nstdout={res.stdout!r}") from err
    check(isinstance(data, dict), f"JSON 顶层非对象：{args}")
    return data


def held_info(bin_dir: Path, wt: Path, env: dict) -> tuple[dict, set[str]]:
    st = run_json([str(bin_dir / "aigit"), "-C", str(wt), "agent", "status", "--json"], wt, env)
    check(st.get("ok") is True, f"agent status 失败：{st}")
    wt_real = os.path.realpath(wt)
    for entry in st.get("dirs", []):
        if os.path.realpath(entry.get("dir", "")) == wt_real:
            return entry, {n.get("key") for n in entry.get("held", []) if isinstance(n, dict)}
    return {}, set()


def call_hook(adapter: Path, hook: str, payload: dict, wt: Path, env: dict, expect_ok: bool = True):
    return run([str(adapter), "hook", hook], wt, env, inp=json.dumps(payload), ok=expect_ok)


def init_repo(repo: Path, env: dict) -> None:
    (repo / "src").mkdir(parents=True)
    for args in (
        ["git", "init", "-q", "-b", "main"],
        ["git", "config", "user.name", "claude-smoke"],
        ["git", "config", "user.email", "claude-smoke@example.invalid"],
    ):
        run(args, repo, env)
    (repo / "src" / "a.txt").write_text("alpha 1\nalpha 2\n", encoding="utf-8")
    (repo / "src" / "b.txt").write_text("beta 1\nbeta 2\n", encoding="utf-8")
    run(["git", "add", "."], repo, env)
    run(["git", "commit", "-qm", "init"], repo, env)
