#!/usr/bin/env python3
"""Reproducible hold-release catch-up benchmark for aigit.

Measures single-boundary catch-up after releasing the last hold with no later
landing and no extra aigit queries triggering catch-up. Records before/after
Git trees (HEAD, HEAD^{tree}, real index tree, refs/aigit/main), dirty/staged
block reasons and latency, and unblocked controls across 1 and 8+ workdirs in
both default (lib) and pure-git (no_lib) modes.
"""
from __future__ import annotations

import argparse, collections, importlib.util, itertools, os, sys, tempfile
from pathlib import Path
from typing import Any, NamedTuple

_BENCH_DIR = Path(__file__).resolve().parent
sys.path = [p for p in sys.path if Path(p or ".").resolve() != _BENCH_DIR]  # avoid shadowing stdlib queue
sys.dont_write_bytecode = True


def _load_mod(name: str, path: Path) -> Any:
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


cb: Any = _load_mod("bench_collaboration", _BENCH_DIR / "collaboration.py")
qb: Any = cb.qb

ALL_SCENARIOS = ("unblocked_clean", "unblocked_disjoint", "blocked_dirty", "blocked_staged")
RELEASE_MODES = ("separate", "combined")
SCENARIO_ROLES = {
    "unblocked_clean": "unblocked_control", "unblocked_disjoint": "unblocked_control",
    "blocked_dirty": "blocked", "blocked_staged": "blocked",
}
BASE_LINES = [f"line {i:02d}" for i in range(1, 11)]
MEASUREMENT_NOTES = [
    "All latencies are end-to-end wall-clock ms (timing_scope='end_to_end') of the single post-release safe boundary.",
    "After releasing the last hold, no further landing occurs and AIGIT_NO_RUNNER=1 prevents background queue run from masking catch-up.",
    "Before/after Git trees (HEAD, HEAD^{tree}, real index write-tree, refs/aigit/main^{tree}, porcelain) are inspected via pure git commands with zero extra aigit queries.",
    "count=1 connects exactly 1 workdir (w00) and lands peer updates via center publish+enqueue; count>=2 uses w01 `aigit land` and verifies idle peers (w02..) catch up during spread.",
    "unblocked_clean and unblocked_disjoint are unblocked controls; blocked_dirty (worktree edit) and blocked_staged (real-index staged-only entry) verify safe blocking, preservation, and non-swallowed local publish.",
    "GIT_TRACE2_EVENT counts come from a separate single probe outside timed rounds.",
]


class BinSet(NamedTuple):
    label: str
    bin_dir: Path
    aigit: Path


class Workspace(NamedTuple):
    repo: Path
    workdirs: list[Path]
    count: int


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Benchmark aigit post-hold-release catch-up and block reasons.")
    for name, kw in (
        ("--bin-dir", {"default": None, "help": "Directory containing baseline aigit executable (required)."}),
        ("--compare-bin-dir", {"default": None, "help": "Optional comparison binary directory."}),
        ("--counts", {"default": "1,8"}), ("--modes", {"default": "lib,no_lib"}),
        ("--scenarios", {"default": ",".join(ALL_SCENARIOS)}), ("--release-mode", {"choices": RELEASE_MODES, "default": "separate"}),
        ("--warmup", {"type": int, "default": 1}), ("--rounds", {"type": int, "default": 2}), ("--iters", {"type": int, "default": 3}),
        ("--order", {"choices": ("alternate", "fixed"), "default": "alternate"}), ("--out", {"default": None}), ("--compact", {"action": "store_true"}),
    ):
        ap.add_argument(name, **kw)
    return ap.parse_args(argv)


def resolve_bin_dir(raw: str, label: str) -> BinSet:
    d = Path(raw).resolve()
    if not d.is_dir():
        raise ValueError(f"{label} --bin-dir not found: {d}")
    name = "aigit.exe" if os.name == "nt" and not (d / "aigit").is_file() else "aigit"
    exe = d / name
    if not exe.is_file() or not os.access(exe, os.X_OK):
        raise ValueError(f"{label} missing executable {name!r} in {d}")
    return BinSet(label, d, exe)


def make_bin_env(root: Path, bs: BinSet) -> dict[str, str]:
    home, tmp_dir = root / f"home-{bs.label}", root / f"tmp-{bs.label}"
    for d in (home / ".config", tmp_dir):
        d.mkdir(parents=True, exist_ok=True)
    gitconfig = home / ".gitconfig"
    if not gitconfig.exists():
        gitconfig.write_text("", encoding="utf-8")
    env = dict(qb.make_env(home, gitconfig, tmp_dir), GIT_TERMINAL_PROMPT="0")
    env["PATH"] = f"{bs.bin_dir}{os.pathsep}{env.get('PATH', '')}"
    env["AIGIT_EXE"] = str(bs.aigit)
    return env


def replace_line(text: str, line_no: int, value: str) -> str:
    lines = text.splitlines()
    lines[line_no - 1] = value
    return "\n".join(lines) + "\n"


def line_at(text: str, line_no: int) -> str | None:
    lines = text.splitlines()
    return lines[line_no - 1] if 1 <= line_no <= len(lines) else None


def read_git_state(wd: Path, env: dict[str, str], staged_path: str | None = None) -> dict[str, Any]:
    g = lambda *a: qb.must_run(["git", *a], wd, env)
    snap: dict[str, Any] = {
        "head": g("rev-parse", "HEAD").strip(),
        "head_tree": g("rev-parse", "HEAD^{tree}").strip(),
        "index_tree": g("write-tree").strip(),
        "main": g("rev-parse", "refs/aigit/main").strip(),
        "main_tree": g("rev-parse", "refs/aigit/main^{tree}").strip(),
        "staged_paths": [ln for ln in g("diff", "--cached", "--name-only").splitlines() if ln],
        "worktree_diff_head_paths": [ln for ln in g("diff", "--name-only", "HEAD").splitlines() if ln],
        "porcelain": [ln for ln in g("status", "--porcelain").splitlines() if ln],
    }
    if staged_path is not None:
        snap["staged_path"] = staged_path
        snap["staged_blob"] = g("rev-parse", f":{staged_path}").strip()
    return snap


def setup_workspace(root: Path, tag: str, bs: BinSet, base_env: dict[str, str], mode: str, count: int) -> Workspace:
    ws_dir, repo = root / tag, root / tag / "repo"
    repo.mkdir(parents=True)
    env, norun = cb.mode_env(base_env, mode), cb.mode_env(base_env, mode, no_runner=True)
    qb.must_run(["git", "init", "-q", "--object-format=sha1", "-b", "main"], repo, base_env)
    qb.must_run(["git", "config", "user.name", "bench"], repo, base_env)
    qb.must_run(["git", "config", "user.email", "bench@example.invalid"], repo, base_env)
    for name, body in (
        ("peer_hold.txt", "\n".join(BASE_LINES) + "\n"),
        ("local_only.txt", "local init\n"),
        ("staged_other.txt", "staged init\n"),
    ):
        (repo / name).write_text(body, encoding="utf-8")
    qb.must_run(["git", "add", "-A"], repo, base_env)
    qb.must_run(["git", "commit", "-qm", "init"], repo, dict(base_env, GIT_AUTHOR_DATE=cb.FIXED_DATE, GIT_COMMITTER_DATE=cb.FIXED_DATE))
    cb.must_json(bs.aigit, repo, norun, "init")
    workdirs = [ws_dir / f"w{i:02d}" for i in range(count)]
    for w in workdirs:
        cb.must_json(bs.aigit, repo, norun, "connect", str(w))
    cb.settle_queue_run(bs.aigit, repo, env)
    got = len((cb.must_json(bs.aigit, repo, norun, "dirs")[0]).get("dirs") or [])
    if got != count:
        raise RuntimeError(f"expected {count} connected workdirs, got {got}")
    return Workspace(repo, workdirs, count)


def peer_land(
    ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, start_main: str, tag: str, seq: int,
) -> tuple[str, str, str, bool | None]:
    env, norun = cb.mode_env(base_env, mode), cb.mode_env(base_env, mode, no_runner=True)
    base_peer = qb.must_run(["git", "show", f"{start_main}:peer_hold.txt"], ws.repo, base_env)
    peer_val = f"peer-{tag}"
    peer_body = replace_line(base_peer, 2, peer_val)
    if ws.count == 1:
        tmp_idx = ws.repo.parent / f"peer-index-{seq}"
        idx_env = dict(base_env, GIT_INDEX_FILE=str(tmp_idx))
        try:
            qb.must_run(["git", "read-tree", start_main], ws.repo, idx_env)
            blob = qb.must_run(["git", "hash-object", "-w", "--stdin"], ws.repo, base_env, peer_body).strip()
            qb.must_run(["git", "update-index", "--add", "--cacheinfo", f"100644,{blob},peer_hold.txt"], ws.repo, idx_env)
            tree = qb.must_run(["git", "write-tree"], ws.repo, idx_env).strip()
        finally:
            if tmp_idx.exists():
                tmp_idx.unlink()
        cid = f"cc{seq:030x}"
        ver = qb.must_run(["git", "commit-tree", tree, "-p", start_main], ws.repo, base_env, f"peer {tag}\n\nAigit-Change: {cid}\n").strip()
        qb.run_request(bpath, ws.repo, norun, {"op": "publish", "change": cid, "commit": ver})
        enq = qb.run_request(bpath, ws.repo, norun, {"op": "enqueue", "change": cid, "version": ver})
        target = enq.get("candidate")
        if enq.get("state") != "landed" or not qb.is_hex40(target):
            raise RuntimeError(f"center peer enqueue did not land: {enq}")
    else:
        (ws.workdirs[1] / "peer_hold.txt").write_text(peer_body, encoding="utf-8")
        d_l, _ = cb.must_json(bpath, ws.workdirs[1], norun, "land", "-m", f"peer {tag}")
        target = (d_l.get("work") or {}).get("main")
        if (d_l.get("entry") or {}).get("state") != "landed" or not qb.is_hex40(target):
            raise RuntimeError(f"peer workdir land did not land: {d_l.get('entry')}")
    cb.settle_queue_run(bpath, ws.repo, env)
    target_tree = qb.must_run(["git", "rev-parse", f"{target}^{{tree}}"], ws.repo, base_env).strip()
    idle_ok = None if ws.count < 3 else all(
        qb.must_run(["git", "rev-parse", "HEAD"], wd, base_env).strip() == target
        and line_at((wd / "peer_hold.txt").read_text(encoding="utf-8"), 2) == peer_val
        for wd in ws.workdirs[2:]
    )
    return target, target_tree, peer_val, idle_ok


def prepare_scenario(w0: Path, base_env: dict[str, str], scenario: str, start_main: str, tag: str, stage: str) -> None:
    if scenario == "unblocked_clean":
        return
    if scenario == "unblocked_disjoint":
        if stage == "initial":
            orig = qb.must_run(["git", "show", f"{start_main}:staged_other.txt"], w0, base_env)
            (w0 / "staged_other.txt").write_text(f"staged-other-{tag}\n", encoding="utf-8")
            qb.must_run(["git", "add", "staged_other.txt"], w0, base_env)
            (w0 / "staged_other.txt").write_text(orig, encoding="utf-8")
            (w0 / "local_only.txt").write_text(f"local-v1-{tag}\n", encoding="utf-8")
        else:
            (w0 / "local_only.txt").write_text(f"local-v2-{tag}\n", encoding="utf-8")
    elif scenario == "blocked_dirty":
        base_peer = qb.must_run(["git", "show", f"{start_main}:peer_hold.txt"], w0, base_env)
        ver = "v1" if stage == "initial" else "v2"
        (w0 / "peer_hold.txt").write_text(replace_line(base_peer, 8, f"dirty-{ver}-{tag}"), encoding="utf-8")
    elif scenario == "blocked_staged":
        if stage == "initial":
            base_peer = qb.must_run(["git", "show", f"{start_main}:peer_hold.txt"], w0, base_env)
            (w0 / "peer_hold.txt").write_text(replace_line(base_peer, 5, f"staged-{tag}"), encoding="utf-8")
            qb.must_run(["git", "add", "peer_hold.txt"], w0, base_env)
            (w0 / "peer_hold.txt").write_text(base_peer, encoding="utf-8")
            (w0 / "local_only.txt").write_text(f"safe-v1-{tag}\n", encoding="utf-8")
        else:
            (w0 / "local_only.txt").write_text(f"safe-v2-{tag}\n", encoding="utf-8")


def classify_blocked_reason(
    data: dict[str, Any] | None, rc: int, before: dict[str, Any], caught_up: bool,
) -> dict[str, Any] | None:
    if caught_up:
        return None
    d = data or {}
    paths = [str(p) for p in (d.get("catch_up_blocked") or [])]
    err_msg, conflict = d.get("catch_up_error"), bool(d.get("catch_up_blocked_conflict", False))
    uncommitted = bool(d.get("catch_up_blocked_uncommitted", False))
    if err_msg:
        kind = "catch_up_error"
    elif paths:
        has_staged = any(p in set(before.get("staged_paths") or []) for p in paths)
        has_wt = any(p in set(before.get("worktree_diff_head_paths") or []) for p in paths)
        kind = ("conflict" if conflict else "staged_index" if (has_staged and not has_wt)
                else "staged_and_dirty" if (has_staged and has_wt)
                else "dirty_worktree" if (has_wt or uncommitted) else "local_change")
    else:
        kind = f"cli_error:{d.get('error') or rc}" if rc != 0 else "not_caught_up_no_reason"
    return {"kind": kind, "blocked_paths": paths, "conflict": conflict,
            "uncommitted": uncommitted, "catch_up_error": err_msg}


def verify_preservation(
    w0: Path, base_env: dict[str, str], scenario: str, start_main: str, tag: str,
    peer_val: str, before: dict[str, Any], after: dict[str, Any], data: dict[str, Any],
) -> tuple[bool, bool, str | None]:
    pub, pub_ok = data.get("published"), qb.is_hex40(data.get("published"))
    if scenario == "unblocked_clean":
        ok = after["index_tree"] == after["head_tree"] and not after["porcelain"] and pub is None
        return ok, pub_ok, None if ok else "clean catch-up left unexpected dirty state or published commit"
    if scenario == "unblocked_disjoint":
        ok = (
            (w0 / "local_only.txt").read_text(encoding="utf-8") == f"local-v2-{tag}\n"
            and qb.must_run(["git", "show", ":staged_other.txt"], w0, base_env) == f"staged-other-{tag}\n"
            and after.get("staged_blob") == before.get("staged_blob")
            and line_at((w0 / "peer_hold.txt").read_text(encoding="utf-8"), 2) == peer_val
            and pub_ok and qb.must_run(["git", "show", f"{pub}:local_only.txt"], w0, base_env) == f"local-v2-{tag}\n"
        )
        return ok, pub_ok, None if ok else "unblocked_disjoint drifted local file, unrelated staged entry, or published commit"
    if scenario == "blocked_dirty":
        wt = (w0 / "peer_hold.txt").read_text(encoding="utf-8")
        ok = (
            line_at(wt, 8) == f"dirty-v2-{tag}" and line_at(wt, 2) != peer_val
            and after["index_tree"] == before["index_tree"] and pub_ok
            and line_at(qb.must_run(["git", "show", f"{pub}:peer_hold.txt"], w0, base_env), 8) == f"dirty-v2-{tag}"
        )
        return ok, pub_ok, None if ok else "blocked_dirty failed to preserve dirty worktree, index, or safe local publish"
    base_peer = qb.must_run(["git", "show", f"{start_main}:peer_hold.txt"], w0, base_env)
    ok = (
        (w0 / "peer_hold.txt").read_text(encoding="utf-8") == base_peer
        and after["index_tree"] == before["index_tree"]
        and after.get("staged_blob") == before.get("staged_blob")
        and line_at(qb.must_run(["git", "show", ":peer_hold.txt"], w0, base_env), 5) == f"staged-{tag}"
        and (w0 / "local_only.txt").read_text(encoding="utf-8") == f"safe-v2-{tag}\n"
        and pub_ok and qb.must_run(["git", "show", f"{pub}:local_only.txt"], w0, base_env) == f"safe-v2-{tag}\n"
        and line_at(qb.must_run(["git", "show", f"{pub}:peer_hold.txt"], w0, base_env), 5) == line_at(base_peer, 5)
    )
    return ok, pub_ok, None if ok else "blocked_staged failed to preserve real index, worktree, or leak-free local publish"


def reset_workdir(
    w0: Path, bpath: Path, base_env: dict[str, str], norun: dict[str, str], scenario: str, target_main: str,
) -> None:
    cur_head = qb.must_run(["git", "rev-parse", "HEAD"], w0, base_env).strip()
    if scenario != "unblocked_clean" or cur_head != target_main:
        qb.must_run(["git", "reset", "--hard", "-q", cur_head], w0, base_env)
        qb.must_run(["git", "clean", "-fdq"], w0, base_env)
        cb.must_json(bpath, w0, norun, "sync")
    final_head = qb.must_run(["git", "rev-parse", "HEAD"], w0, base_env).strip()
    porc = qb.must_run(["git", "status", "--porcelain"], w0, base_env).strip()
    if final_head != target_main or porc:
        raise RuntimeError(f"reset failed: head={final_head} target={target_main} porcelain={porc!r}")


def evaluate_trial(
    w0: Path, base_env: dict[str, str], scenario: str, tag: str, peer_val: str,
    meta: dict[str, Any], before: dict[str, Any], after: dict[str, Any],
    rc: int, data: dict[str, Any], ms: float,
) -> tuple[dict[str, Any], str | None]:
    start_main, start_tree = meta["start_main"], meta["start_tree"]
    target_main, target_tree = meta["target_main"], meta["target_tree"]
    no_extra_land = before["main"] == target_main and after["main"] == target_main
    caught_up = (
        rc == 0 and after["head"] == target_main and after["head_tree"] == target_tree
        and data.get("base") == target_main and data.get("behind") is False
        and line_at((w0 / "peer_hold.txt").read_text(encoding="utf-8"), 2) == peer_val
    )
    reason = classify_blocked_reason(data, rc, before, caught_up)
    preserved, pub_ok, pres_err = verify_preservation(
        w0, base_env, scenario, start_main, tag, peer_val, before, after, data,
    )
    want_cu = SCENARIO_ROLES[scenario] == "unblocked_control"
    want_kind = "dirty_worktree" if scenario == "blocked_dirty" else ("staged_index" if scenario == "blocked_staged" else None)
    blocked_ok = (
        not want_cu and rc == 0 and not caught_up
        and after["head"] == start_main and after["head_tree"] == start_tree
        and data.get("behind") is True and reason is not None
        and reason["kind"] == want_kind and "peer_hold.txt" in reason["blocked_paths"]
    )
    errs = [m for cond, m in (
        (not meta["stayed_held"], "held workdir moved during peer landing"),
        (meta["idle_ok"] is False, "idle peer workdir did not catch up during spread"),
        (not meta["stayed_partial"], "workdir moved after releasing only first of two holds"),
        (before["head"] != start_main, "workdir moved before post-release boundary"),
        (not no_extra_land, f"main advanced after last release: expected {target_main}, got {after['main']}"),
        (not meta["no_qlog"], "unexpected background queue.log created"),
        (want_cu and not caught_up, f"unblocked scenario failed to catch up on single boundary: reason={reason}"),
        (not want_cu and not blocked_ok, f"blocked scenario did not block as expected: caught_up={caught_up}, reason={reason}"),
        (bool(pres_err), pres_err or ""),
    ) if cond]
    trial = {
        "tag": tag, "start_main": start_main, "start_tree": start_tree,
        "target_main": target_main, "target_tree": target_tree,
        "before": before, "after": after, "latency_ms": round(ms, 3),
        "stayed_held": meta["stayed_held"], "idle_ok": meta["idle_ok"],
        "stayed_partial": meta["stayed_partial"], "no_extra_land": no_extra_land,
        "no_qlog": meta["no_qlog"], "caught_up": caught_up, "blocked_ok": blocked_ok,
        "blocked_reason": reason, "published": data.get("published") if pub_ok else None,
        "preserved": preserved,
    }
    return trial, ("; ".join(errs) if errs else None)


def run_trial(
    ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, scenario: str,
    release_mode: str, tag: str, seq: int, trace_file: Path | None = None,
) -> tuple[dict[str, Any], str | None]:
    w0, norun = ws.workdirs[0], cb.mode_env(base_env, mode, no_runner=True)
    start_main = qb.must_run(["git", "rev-parse", "refs/aigit/main"], ws.repo, base_env).strip()
    start_tree = qb.must_run(["git", "rev-parse", f"{start_main}^{{tree}}"], ws.repo, base_env).strip()
    for key in ("bench-a", "bench-b"):
        cb.must_json(bpath, w0, norun, "hold", key, "--for", "600")
    prepare_scenario(w0, base_env, scenario, start_main, tag, "initial")
    target_main, target_tree, peer_val, idle_ok = peer_land(ws, bpath, base_env, mode, start_main, tag, seq)
    stayed_held = qb.must_run(["git", "rev-parse", "HEAD"], w0, base_env).strip() == start_main

    if release_mode == "separate":
        if cb.must_json(bpath, w0, norun, "hold", "--release", "bench-a")[0].get("held") is not True:
            raise RuntimeError("expected held=true after releasing first hold")
        cb.aigit_json(bpath, w0, norun, "publish", "--catch-up")
    else:
        cb.aigit_json(bpath, w0, norun, "publish", "--release-hold", "bench-a", "--catch-up")
    stayed_partial = qb.must_run(["git", "rev-parse", "HEAD"], w0, base_env).strip() == start_main
    prepare_scenario(w0, base_env, scenario, start_main, tag, "final")

    if release_mode == "separate":
        if cb.must_json(bpath, w0, norun, "hold", "--release", "bench-b")[0].get("held") is not False:
            raise RuntimeError("expected held=false after releasing last hold")
        boundary_args = ("publish", "--catch-up")
    else:
        boundary_args = ("publish", "--release-hold", "bench-b", "--catch-up")

    staged_path = {"blocked_staged": "peer_hold.txt", "unblocked_disjoint": "staged_other.txt"}.get(scenario)
    before = read_git_state(w0, base_env, staged_path)
    qlog = ws.repo / ".git" / "aigit" / "queue.log"
    qlog_before = qlog.exists()
    cu_env = norun if trace_file is None else dict(norun, GIT_TRACE2_EVENT=str(trace_file))
    rc, data, err, ms = cb.aigit_json(bpath, w0, cu_env, *boundary_args)
    after = read_git_state(w0, base_env, staged_path)
    if not isinstance(data, dict):
        reset_workdir(w0, bpath, base_env, norun, scenario, target_main)
        return {"tag": tag, "latency_ms": round(ms, 3), "before": before, "after": after}, f"non-JSON publish rc={rc}: {err}"
    meta = {
        "start_main": start_main, "start_tree": start_tree, "target_main": target_main,
        "target_tree": target_tree, "stayed_held": stayed_held, "idle_ok": idle_ok,
        "stayed_partial": stayed_partial, "no_qlog": (not qlog.exists() and not qlog_before),
    }
    trial, fail_msg = evaluate_trial(w0, base_env, scenario, tag, peer_val, meta, before, after, rc, data, ms)
    reset_workdir(w0, bpath, base_env, norun, scenario, target_main)
    return trial, fail_msg


def build_observations(scenario: str, trials: list[dict[str, Any]]) -> dict[str, Any]:
    n, caught = len(trials), sum(1 for t in trials if t.get("caught_up"))
    blocked = sum(1 for t in trials if t.get("blocked_ok"))
    reasons: collections.Counter[str] = collections.Counter()
    for t in trials:
        r = t.get("blocked_reason")
        if isinstance(r, dict):
            reasons[f"{r['kind']}:{','.join(r['blocked_paths'])}" if r["blocked_paths"] else str(r["kind"])] += 1
    sample = trials[-1] if trials else None
    sample_view = None if sample is None else {
        k: sample.get(k) for k in ("tag", "start_main", "target_main", "target_tree",
                                   "before", "after", "blocked_reason", "caught_up", "published", "latency_ms")
    }
    is_blk = SCENARIO_ROLES[scenario] == "blocked"
    return {
        "trials": n,
        "stayed_behind_while_held": sum(1 for t in trials if t.get("stayed_held")),
        "idle_peers_caught_up": sum(1 for t in trials if t.get("idle_ok")) if any(t.get("idle_ok") is not None for t in trials) else None,
        "stayed_behind_after_first_release": sum(1 for t in trials if t.get("stayed_partial")),
        "no_extra_landing_after_release": sum(1 for t in trials if t.get("no_extra_land")),
        "masked_by_next_landing": sum(1 for t in trials if not t.get("no_extra_land")),
        "no_extra_query_triggered_catch_up": True,
        "no_background_runner_log": sum(1 for t in trials if t.get("no_qlog")),
        "caught_up_on_first_boundary": caught, "caught_up_rate": round(caught / n, 4) if n else None, "not_caught_up": n - caught,
        "blocked_as_expected": blocked if is_blk else None, "blocked_rate": round(blocked / n, 4) if (n and is_blk) else None,
        "blocked_reasons": dict(reasons),
        "published_local_version": sum(1 for t in trials if t.get("published")),
        "local_and_index_preserved": sum(1 for t in trials if t.get("preserved")),
        "git_trees": {
            "before_head_at_start": sum(1 for t in trials if (t.get("before") or {}).get("head") == t.get("start_main")),
            "after_head_at_target": sum(1 for t in trials if (t.get("after") or {}).get("head") == t.get("target_main")),
            "after_head_tree_matches_target": sum(1 for t in trials if (t.get("after") or {}).get("head_tree") == t.get("target_tree")),
            "after_index_tree_matches_before": sum(1 for t in trials if (t.get("after") or {}).get("index_tree") == (t.get("before") or {}).get("index_tree")),
            "after_index_tree_matches_target": sum(1 for t in trials if (t.get("after") or {}).get("index_tree") == t.get("target_tree")),
            "sample_trial": sample_view,
        },
    }


def compare_case(base: dict[str, Any], cand: dict[str, Any], scenario: str) -> dict[str, Any] | None:
    comp = qb.compare_metrics(base, cand)
    if comp is None:
        return None
    bt, ct = base.get("throughput_ops_per_sec"), cand.get("throughput_ops_per_sec")
    if bt and ct:
        comp["throughput_delta_ops_per_sec"] = round(ct - bt, 3)
        comp["throughput_delta_pct"] = round(((ct - bt) / bt) * 100.0, 2)
    bo, co = base.get("observations") or {}, cand.get("observations") or {}
    key = "caught_up_rate" if SCENARIO_ROLES[scenario] == "unblocked_control" else "blocked_rate"
    if bo.get(key) is not None and co.get(key) is not None:
        comp[f"{key}_delta"] = round(co[key] - bo[key], 4)
    return comp


def build_not_measured(args: argparse.Namespace, counts: list[int], modes: list[str], scenarios: list[str]) -> list[dict[str, str]]:
    notes: list[dict[str, str]] = [
        {"item": "host_agent_turn_end", "reason": "aigit-agent hook turn-end release/wake path and real hosts/models are excluded; this script isolates aigit CLI safe-boundary catch-up."},
        {"item": "extra_block_variants", "reason": "same_line_conflict, ignored_file, aigit.follow=false, aigit.followCommand, own_missed_landing, and midway_git_op are not covered in this script."},
    ]
    for plan_c in (1, 8, 16):
        if plan_c not in counts:
            notes.append({"item": f"count={plan_c}", "reason": f"plan.md {plan_c}-workdir scale was not included in --counts."})
    for m in qb.ALL_MODES:
        if m not in modes:
            notes.append({"item": f"mode={m}", "reason": "excluded by --modes."})
    for s in ALL_SCENARIOS:
        if s not in scenarios:
            notes.append({"item": f"scenario={s}", "reason": "excluded by --scenarios."})
    other_rel = "combined" if args.release_mode == "separate" else "separate"
    notes.append({"item": f"release_mode={other_rel}", "reason": f"only --release-mode={args.release_mode} was executed."})
    if args.compare_bin_dir is None:
        notes.append({"item": "candidate_comparison", "reason": "--compare-bin-dir was not provided (single binary set run)."})
    small_c = [c for c in counts if c < 3]
    if small_c:
        notes.append({"item": f"idle_peers_caught_up(counts={','.join(map(str, small_c))})",
                      "reason": "counts < 3 have no extra idle peer workdirs beyond the held target (and peer lander for count=2)."})
    if args.rounds < 5 or args.iters < 20:
        notes.append({"item": "plan_full_sample_size", "reason": f"small sample executed (rounds={args.rounds}, iters={args.iters}; plan.md full baseline is rounds=5, iters=20)."})
    return notes


def run_case(
    root: Path, trace_dir: Path, bin_sets: list[BinSet], envs: dict[str, dict[str, str]],
    count: int, mode: str, scenario: str, args: argparse.Namespace, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    workspaces, seq_ctr = {}, itertools.count(1)
    def fail(phase: str, label: str, msg: str, rnd: int | None = None) -> None:
        failures.append({"phase": phase, "binary": label, "count": count, "mode": mode, "scenario": scenario,
                         **({} if rnd is None else {"round": rnd}), "message": msg})
    for bs in bin_sets:
        ws = setup_workspace(root, f"ws-c{count}-{mode}-{scenario}-{bs.label}", bs, envs[bs.label], mode, count)
        workspaces[bs.label] = ws
        for w in range(args.warmup):
            try:
                if werr := run_trial(ws, bs.aigit, envs[bs.label], mode, scenario, args.release_mode, f"w{w}", next(seq_ctr))[1]:
                    fail("warmup", bs.label, werr)
            except Exception as exc:
                fail("warmup", bs.label, str(exc))
    st = {bs.label: {"samples": [], "wall_s": 0.0, "failed": 0, "trials": []} for bs in bin_sets}
    for r in range(args.rounds):
        order = list(reversed(bin_sets)) if (len(bin_sets) == 2 and args.order == "alternate" and r % 2 == 1) else bin_sets
        for bs in order:
            acc = st[bs.label]
            for it in range(args.iters):
                try:
                    tr, err = run_trial(workspaces[bs.label], bs.aigit, envs[bs.label], mode, scenario, args.release_mode, f"r{r}i{it}", next(seq_ctr))
                    acc["trials"].append(tr)
                    if err:
                        acc["failed"] += 1
                        fail("measure", bs.label, err, r)
                    else:
                        acc["samples"].append(tr["latency_ms"])
                        acc["wall_s"] += tr["latency_ms"] / 1000.0
                except Exception as exc:
                    acc["failed"] += 1
                    fail("measure", bs.label, str(exc), r)
    case: dict[str, Any] = {
        "count": count, "connected_workdirs": count, "peer_land_via": "center_enqueue" if count == 1 else "peer_workdir_land",
        "mode": mode, "scenario": scenario, "role": SCENARIO_ROLES[scenario], "release_mode": args.release_mode, "timing_scope": "end_to_end",
    }
    for bs in bin_sets:
        tf, trace2 = trace_dir / f"c{count}-{mode}-{scenario}-{bs.label}.jsonl", None
        try:
            if terr := run_trial(workspaces[bs.label], bs.aigit, envs[bs.label], mode, scenario, args.release_mode, "trace2", next(seq_ctr), tf)[1]:
                fail("trace2", bs.label, terr)
            else:
                trace2 = qb.parse_trace2_file(tf)
        except Exception as exc:
            fail("trace2", bs.label, str(exc))
        entry = cb.summarize_tput(st[bs.label]["samples"], st[bs.label]["failed"], st[bs.label]["wall_s"], trace2)
        entry["observations"] = build_observations(scenario, st[bs.label]["trials"])
        case[bs.label] = entry
    if len(bin_sets) == 2:
        case["comparison"] = compare_case(case["baseline"], case["candidate"], scenario)
    return case


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        counts = qb.parse_counts(args.counts)
        if any(c < 1 for c in counts) or args.warmup < 0 or args.rounds < 1 or args.iters < 1:
            raise ValueError("--counts entries must be >= 1; --warmup >= 0; --rounds and --iters >= 1")
        modes = qb.parse_csv_choices(args.modes, qb.ALL_MODES, "--modes")
        scenarios = qb.parse_csv_choices(args.scenarios, ALL_SCENARIOS, "--scenarios")
        if not args.bin_dir:
            raise ValueError("--bin-dir is required")
        bin_sets = [resolve_bin_dir(args.bin_dir, "baseline")]
        if args.compare_bin_dir is not None:
            bin_sets.append(resolve_bin_dir(args.compare_bin_dir, "candidate"))
    except ValueError as exc:
        qb.emit_json({"ok": False, "schema_version": 1, "error": str(exc),
                      "not_measured": [], "failures": [{"phase": "args", "message": str(exc)}]}, args.out, args.compact)
        return 2
    failures, cases, bin_info, env_info = [], [], {}, {}
    with tempfile.TemporaryDirectory(prefix="aigit-hold-catchup-") as tmp_str:
        root = Path(tmp_str)
        trace_dir = root / "traces"
        trace_dir.mkdir(parents=True)
        envs = {bs.label: make_bin_env(root, bs) for bs in bin_sets}
        try:
            env_info = qb.collect_env_info(root, envs["baseline"])
            bin_info = {
                bs.label: {"bin_dir": str(bs.bin_dir), "aigit": str(bs.aigit),
                           "version": qb.must_run([str(bs.aigit), "--version"], root, envs[bs.label]).strip()}
                for bs in bin_sets
            }
            for count, mode, scenario in itertools.product(counts, modes, scenarios):
                cases.append(run_case(root, trace_dir, bin_sets, envs, count, mode, scenario, args, failures))
        except Exception as exc:
            failures.append({"phase": "fatal", "message": str(exc)})
    report = {
        "ok": not failures, "schema_version": 1, "timing_scope": "end_to_end",
        "measurement_notes": MEASUREMENT_NOTES, "environment": env_info,
        "config": {"counts": counts, "modes": modes, "scenarios": scenarios,
                   "release_mode": args.release_mode, "warmup": args.warmup,
                   "rounds": args.rounds, "iters": args.iters, "order": args.order},
        "binaries": bin_info, "cases": cases,
        "not_measured": build_not_measured(args, counts, modes, scenarios),
        "failures": failures,
    }
    qb.emit_json(report, args.out, args.compact)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
