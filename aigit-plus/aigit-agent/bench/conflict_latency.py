#!/usr/bin/env python3
"""Two-stage conflict visibility and real aigit-agent hook delivery benchmark.

Complements bench/collaboration.py by pairing Stage 1 (2nd-party publish ->
queryable conflict) with Stage 2 (real `aigit-agent hook` delivery on a
relevant tool), plus unrelated-tool silence and post-resolve false-positive
checks across 1 (no-conflict control), 8, and 16 workdirs in lib/no_lib modes.
"""
from __future__ import annotations

import argparse
import importlib.util
import itertools
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any, NamedTuple

sys.dont_write_bytecode = True


def _load_mod(name: str, path: Path) -> Any:
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


_AGENT_BENCH = Path(__file__).resolve().parent
cb: Any = _load_mod("bench_collaboration", _AGENT_BENCH.parents[2] / "bench" / "collaboration.py")
qb: Any = cb.qb
hb: Any = _load_mod("agent_hookbench", _AGENT_BENCH / "hookbench.py")

ALL_HOSTS = ("claude", "codex", "agy", "dsh")
METRIC_KEYS = (
    "publish_visible", "status_query", "conflict_queryable",
    "agent_reply", "end_to_end_delivery",
    "unrelated_read", "unrelated_edit", "resolve_edit",
)
MEASUREMENT_NOTES = [
    "All latencies are end-to-end wall-clock ms (timing_scope='end_to_end'); no human or model wait time is included.",
    "count=1 runs a single-workdir no-conflict control (connected_workdirs=1) checking zero false conflicts and zero false replies.",
    "count>=2 runs w00 (opened first) + w01 (opened later, active built-in hook session) + count-2 active background workdirs.",
    "Stage 1 records 2nd-party `publish --path shared.txt` (`publish_visible`) and `status --no-plugins` (`status_query`, sum=`conflict_queryable`).",
    "Stage 2 records real `aigit-agent hook <host>` delivery on relevant `Edit shared.txt` (`agent_reply`, plus `PreInvocation` for agy); `end_to_end_delivery` = `publish_visible` + `agent_reply`.",
    "Each conflict trial checks unrelated Read/Edit silence and post-resolve silence + center clearing; post-check adds a direct undelivered-conflict resolve check.",
    "GIT_TRACE2_EVENT counts are collected in a separate single probe on Stage 2 outside timed rounds.",
]


class BinSet(NamedTuple):
    label: str
    bin_dir: Path
    aigit: Path
    agent: Path


class RunState(NamedTuple):
    ws: Any
    env: dict[str, str]
    w0_id: str | None
    main_sha: str


class HookRes(NamedTuple):
    ok: bool
    text: str
    ms: float
    err: str
    has_stderr: bool


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Benchmark conflict visibility and real aigit-agent hook delivery.")
    for name, kw in (
        ("baseline", {"help": "Directory containing baseline aigit and aigit-agent binaries."}),
        ("candidate", {"nargs": "?", "default": None, "help": "Optional comparison binary directory."}),
        ("--counts", {"default": "1,8,16"}), ("--modes", {"default": "lib,no_lib"}),
        ("--hosts", {"default": "claude", "help": "Comma-separated built-in hosts: claude,codex,agy,dsh."}),
        ("--warmup", {"type": int, "default": 5}), ("--rounds", {"type": int, "default": 5}),
        ("--iters", {"type": int, "default": 20}), ("--order", {"choices": ("alternate", "fixed"), "default": "alternate"}),
        ("--out", {"default": None}), ("--compact", {"action": "store_true"}),
    ):
        ap.add_argument(name, **kw)
    return ap.parse_args(argv)


def resolve_bin_set(raw: str, label: str) -> BinSet:
    d = Path(raw).resolve()
    if not d.is_dir():
        raise ValueError(f"{label} binary directory not found: {d}")
    found: list[Path] = []
    for name in ("aigit", "aigit-agent"):
        p = d / (f"{name}.exe" if os.name == "nt" and not (d / name).is_file() else name)
        if not p.is_file() or not os.access(p, os.X_OK):
            raise ValueError(f"{label} missing executable {name!r} in {d}")
        found.append(p)
    return BinSet(label, d, found[0], found[1])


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


def extract_reply(host: str, stdout: str) -> tuple[str, str | None]:
    raw = stdout.strip()
    if not raw:
        return "", None
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        return "", f"invalid hook JSON ({exc}): {raw[:160]!r}"
    if not isinstance(data, dict):
        return "", f"non-object hook JSON: {raw[:160]!r}"
    if host in ("claude", "codex"):
        return (((data.get("hookSpecificOutput") or {}).get("additionalContext") or "") or data.get("reason") or ""), None
    if host == "agy":
        parts = [((s.get("systemMessage") or {}).get("systemMessage") or "") for s in (data.get("injectSteps") or []) if isinstance(s, dict)]
        return ("\n".join(p for p in parts if p).strip() or data.get("reason") or ""), None
    return (data.get("text") or data.get("reason") or ""), None


def invoke_hook(
    bs: BinSet, env: dict[str, str], host: str, kind: str, wd: Path, file_path: Path,
) -> HookRes:
    ev, body = hb.build_payload(host, kind, str(wd), str(file_path))
    rc, out, err, ms = qb.run_cmd([str(bs.agent), "hook", host, ev], wd, env, json.dumps(body))
    err_s = err.strip()
    if rc != 0:
        return HookRes(False, "", ms, f"hook {host}/{ev} rc={rc} stderr={err_s!r}", bool(err_s))
    text, perr = extract_reply(host, out)
    if perr:
        return HookRes(False, "", ms, perr, bool(err_s))
    if host == "agy" and kind in ("post_edit", "post_read"):
        if text:
            return HookRes(False, text, ms, f"agy {ev} unexpectedly returned reply text: {text[:120]!r}", bool(err_s))
        bm = {"conversationId": "s1", "rootConversationId": "s1", "cwd": str(wd), "hookEventName": "PreInvocation", "invocationNum": 2}
        rc2, out2, err2, ms2 = qb.run_cmd([str(bs.agent), "hook", host, "PreInvocation"], wd, env, json.dumps(bm))
        ms += ms2
        comb_err = "\n".join(x for x in (err_s, err2.strip()) if x)
        if rc2 != 0:
            return HookRes(False, "", ms, f"hook agy/PreInvocation rc={rc2} stderr={comb_err!r}", bool(comb_err))
        text, perr = extract_reply(host, out2)
        if perr:
            return HookRes(False, "", ms, perr, bool(comb_err))
        return HookRes(not comb_err, text, ms, comb_err, bool(comb_err))
    return HookRes(not err_s, text, ms, err_s, bool(err_s))


def is_conflict_reply(text: str) -> bool:
    return bool(text) and ("shared.txt" in text) and ("w00" in text or "另一个工作目录" in text)


def _has_any_conflict(data: dict[str, Any] | None) -> bool:
    return bool(((data or {}).get("status") or {}).get("conflicts"))


def init_run_state(
    root: Path, tag: str, bs: BinSet, bin_env: dict[str, str], mode: str, count: int, host: str,
) -> RunState:
    ws = cb.make_workspace(root, tag, bs.aigit, bin_env, mode, count)
    env = cb.mode_env(bin_env, mode)
    main_sha = qb.must_run(["git", "rev-parse", "refs/aigit/main"], ws.repo, env).strip()
    w0_id = None
    if count >= 2:
        for i in range(2, count):
            cb.must_json(bs.aigit, ws.workdirs[i], env, "publish", "--path", cb.write_wd(ws, i, f"bg-open {i}\n"))
        cb.write_shared(ws.workdirs[0], 0, "seed-A")
        d0, _ = cb.must_json(bs.aigit, ws.workdirs[0], env, "publish", "--path", "shared.txt")
        w0_id = ((d0.get("status") or {}).get("change") or {}).get("id")
        if not isinstance(w0_id, str) or not w0_id:
            raise RuntimeError(f"w00 seed publish missing change id: {d0}")
    target = ws.workdirs[0 if count == 1 else 1]
    h0 = invoke_hook(bs, env, host, "session_start", target, target / "shared.txt")
    if not h0.ok:
        raise RuntimeError(f"session_start failed: {h0.err}")
    cb.write_shared(target, 9, "seed-target")
    h1 = invoke_hook(bs, env, host, "post_edit", target, target / "shared.txt")
    if not h1.ok or h1.text:
        raise RuntimeError(f"seed edit failed ok={h1.ok} text={h1.text!r} err={h1.err!r}")
    return RunState(ws, env, w0_id, main_sha)


def new_acc() -> dict[str, Any]:
    return {
        "m": {k: {"samples": [], "failed": 0} for k in METRIC_KEYS},
        "c": {k: 0 for k in (
            "trials", "failed_trials", "cleared_before", "s1_pub", "s1_st", "warnings", "stderr",
            "ur_silent", "ue_silent", "disturbed", "s2_ok", "s2_miss", "res_silent", "res_fp",
            "res_cleared", "ctrl_pub_fp", "ctrl_st_fp", "ctrl_rel_silent", "ctrl_rel_fp",
        )},
        "by_kind": {k: {"trials": 0, "stage1_visible": 0, "stage2_delivered": 0, "resolve_clean": 0}
                    for k in ("adjacent", "same_line")},
    }


def _check_stage1(bs: BinSet, wd: Path, env: dict[str, str], expect_with: str | None, tag: str, fail: Any) -> dict[str, Any]:
    cb.write_shared(wd, 4, f"B-{tag}-p")
    rc_p, d_p, err_p, pub_ms = cb.aigit_json(bs.aigit, wd, env, "publish", "--path", "shared.txt")
    pub_c = cb.has_conflict(d_p, "shared.txt", expect_with) if expect_with else _has_any_conflict(d_p)
    pub_ok = rc_p == 0 and isinstance(d_p, dict) and qb.is_hex40(d_p.get("published")) and (pub_c if expect_with else not pub_c)
    if not pub_ok:
        fail(f"stage1 publish mismatch ({tag}) rc={rc_p} conflict={pub_c} err={err_p!r}")
    rc_s, d_s, err_s, st_ms = cb.aigit_json(bs.aigit, wd, env, "status", "--no-plugins")
    st_c = cb.has_conflict(d_s, "shared.txt", expect_with) if expect_with else _has_any_conflict(d_s)
    st_ok = rc_s == 0 and isinstance(d_s, dict) and (st_c if expect_with else not st_c)
    if not st_ok:
        fail(f"stage1 status mismatch ({tag}) rc={rc_s} conflict={st_c} err={err_s!r}")
    return {"pub_ms": pub_ms, "pub_ok": pub_ok, "pub_c": pub_c, "st_ms": st_ms, "st_ok": st_ok, "st_c": st_c,
            "warn": bool((d_p or {}).get("warnings") or (d_s or {}).get("warnings"))}


def _check_unrelated(bs: BinSet, wd: Path, env: dict[str, str], host: str, un_p: Path, tag: str, fail: Any) -> dict[str, Any]:
    hr = invoke_hook(bs, env, host, "post_read", wd, un_p)
    r_ok = hr.ok and not hr.text
    if not r_ok:
        fail(f"unrelated read disturbed ({tag}) ok={hr.ok} text={hr.text!r} err={hr.err!r}")
    un_p.write_text(f"u-{tag}\n", encoding="utf-8")
    he = invoke_hook(bs, env, host, "post_edit", wd, un_p)
    e_ok = he.ok and not he.text
    if not e_ok:
        fail(f"unrelated edit disturbed ({tag}) ok={he.ok} text={he.text!r} err={he.err!r}")
    return {"r_ok": r_ok, "r_ms": hr.ms, "t_r": hr.text, "e_ok": e_ok, "e_ms": he.ms, "t_e": he.text,
            "stderr": int(hr.has_stderr) + int(he.has_stderr)}


def _record_trial(
    acc: dict[str, Any], is_conflict: bool, kind: str | None, cleared_before: bool,
    s1: dict[str, Any], un: dict[str, Any], rel: tuple[HookRes, bool],
    res: tuple[HookRes, bool, bool] | None,
) -> None:
    h_rel, rel_ok = rel
    c = acc["c"]
    trial_ok = s1["pub_ok"] and s1["st_ok"] and un["r_ok"] and un["e_ok"] and rel_ok and (res is None or res[2])
    c["trials"] += 1
    c["failed_trials"] += int(not trial_ok)
    c["warnings"] += int(s1["warn"])
    c["stderr"] += un["stderr"] + int(h_rel.has_stderr) + (int(res[0].has_stderr) if res else 0)
    c["ur_silent"] += int(un["r_ok"])
    c["ue_silent"] += int(un["e_ok"])
    c["disturbed"] += int(bool(un["t_r"])) + int(bool(un["t_e"]))
    metrics = [
        ("publish_visible", s1["pub_ms"], s1["pub_ok"]),
        ("status_query", s1["st_ms"], s1["st_ok"]),
        ("conflict_queryable", s1["pub_ms"] + s1["st_ms"], s1["pub_ok"] and s1["st_ok"]),
        ("unrelated_read", un["r_ms"], un["r_ok"]),
        ("unrelated_edit", un["e_ms"], un["e_ok"]),
        ("agent_reply", h_rel.ms, rel_ok),
        ("end_to_end_delivery", s1["pub_ms"] + h_rel.ms, s1["pub_ok"] and rel_ok),
    ]
    if is_conflict and res is not None:
        h_res, post_cleared, res_ok = res
        c["cleared_before"] += int(cleared_before)
        c["s1_pub"] += int(s1["pub_ok"])
        c["s1_st"] += int(s1["st_ok"])
        c["s2_ok"] += int(rel_ok)
        c["s2_miss"] += int(not rel_ok)
        c["res_silent"] += int(h_res.ok and not h_res.text)
        c["res_fp"] += int(bool(h_res.text))
        c["res_cleared"] += int(post_cleared)
        if kind in acc["by_kind"]:
            bk = acc["by_kind"][kind]
            bk["trials"] += 1
            bk["stage1_visible"] += int(s1["pub_ok"] and s1["st_ok"])
            bk["stage2_delivered"] += int(rel_ok)
            bk["resolve_clean"] += int(res_ok)
        metrics.append(("resolve_edit", h_res.ms, res_ok))
    else:
        c["ctrl_pub_fp"] += int(s1["pub_c"])
        c["ctrl_st_fp"] += int(s1["st_c"])
        c["ctrl_rel_silent"] += int(rel_ok)
        c["ctrl_rel_fp"] += int(bool(h_rel.text))
    for k, ms, ok in metrics:
        if ok:
            acc["m"][k]["samples"].append(ms)
        else:
            acc["m"][k]["failed"] += 1


def _record_trial_exception(acc: dict[str, Any], count: int, kind: str | None) -> None:
    acc["c"]["trials"] += 1
    acc["c"]["failed_trials"] += 1
    for k in METRIC_KEYS:
        if k != "resolve_edit" or count >= 2:
            acc["m"][k]["failed"] += 1
    if count >= 2:
        acc["c"]["s2_miss"] += 1
        if kind in acc["by_kind"]:
            acc["by_kind"][kind]["trials"] += 1


def run_trial(
    rs: RunState, bs: BinSet, host: str, kind: str | None, tag: str, acc: dict[str, Any] | None, fail: Any,
    trace_file: Path | None = None,
) -> None:
    is_conflict = kind is not None
    wd = rs.ws.workdirs[1 if is_conflict else 0]
    sh_p, un_p, env = wd / "shared.txt", wd / ("w01.txt" if is_conflict else "w00.txt"), rs.env
    cleared_before = True
    if is_conflict:
        cb.write_shared(rs.ws.workdirs[0], 3 if kind == "adjacent" else 4, f"A-{kind}-{tag}")
        rc0, d0, err0, _ = cb.aigit_json(bs.aigit, rs.ws.workdirs[0], env, "publish", "--path", "shared.txt")
        if rc0 != 0 or not isinstance(d0, dict):
            raise RuntimeError(f"w00 publish failed ({kind}/{tag}) rc={rc0} err={err0!r}")
        cleared_before = not cb.has_conflict(d0, "shared.txt", None)

    label = f"{kind}/{tag}" if is_conflict else f"ctrl/{tag}"
    s1 = _check_stage1(bs, wd, env, rs.w0_id if is_conflict else None, label, fail)
    un = _check_unrelated(bs, wd, env, host, un_p, label, fail)

    cb.write_shared(wd, 4, f"B-{label}-rel")
    rel_env = env if trace_file is None else dict(env, GIT_TRACE2_EVENT=str(trace_file))
    h_rel = invoke_hook(bs, rel_env, host, "post_edit", wd, sh_p)
    rel_ok = (h_rel.ok and is_conflict_reply(h_rel.text)) if is_conflict else (h_rel.ok and not h_rel.text)
    if not rel_ok:
        fail(f"stage2 relevant tool failed ({label}) ok={h_rel.ok} text={h_rel.text!r} err={h_rel.err!r}")

    res = None
    if is_conflict:
        cb.write_shared(wd, 9, f"B-{label}-res")
        h_res = invoke_hook(bs, env, host, "post_edit", wd, sh_p)
        rc_post, d_post, err_post, _ = cb.aigit_json(bs.aigit, wd, env, "status", "--no-plugins")
        post_cleared = rc_post == 0 and isinstance(d_post, dict) and not cb.has_conflict(d_post, "shared.txt", None)
        res_ok = h_res.ok and not h_res.text and post_cleared
        if not res_ok:
            fail(f"resolve check failed ({label}) ok={h_res.ok} text={h_res.text!r} cleared={post_cleared} err={h_res.err or err_post!r}")
        res = (h_res, post_cleared, res_ok)

    if acc is not None:
        _record_trial(acc, is_conflict, kind, cleared_before, s1, un, (h_rel, rel_ok), res)


def verify_direct_resolve(rs: RunState, bs: BinSet, host: str, fail: Any) -> bool:
    """Resolve an active conflict BEFORE any conflict reply is delivered; must emit zero false positive."""
    w0, w1, env = rs.ws.workdirs[0], rs.ws.workdirs[1], rs.env
    cb.write_shared(w0, 4, "A-direct-res")
    cb.must_json(bs.aigit, w0, env, "publish", "--path", "shared.txt")
    cb.write_shared(w1, 4, "B-direct-res-conf")
    d1, _ = cb.must_json(bs.aigit, w1, env, "publish", "--path", "shared.txt")
    if not cb.has_conflict(d1, "shared.txt", rs.w0_id):
        fail("post_check", "direct-resolve setup failed to create conflict")
        return False
    cb.write_shared(w1, 9, "B-direct-res-clean")
    h = invoke_hook(bs, env, host, "post_edit", w1, w1 / "shared.txt")
    rc_s, d_s, err_s, _ = cb.aigit_json(bs.aigit, w1, env, "status", "--no-plugins")
    cleared = rc_s == 0 and isinstance(d_s, dict) and not cb.has_conflict(d_s, "shared.txt", None)
    if not h.ok or h.text or not cleared:
        fail("post_check", f"direct resolve failed ok={h.ok} text={h.text!r} cleared={cleared} err={h.err or err_s!r}")
        return False
    return True


def build_observations(count: int, acc: dict[str, Any], main_unchanged: bool | None, direct_res: bool | None) -> dict[str, Any]:
    c = acc["c"]
    n = c["trials"]
    rate = lambda v: round(v / n, 4) if n else None
    common = {
        "total_trials": n, "failed_trials": c["failed_trials"],
        "stage1_warnings": c["warnings"], "hook_stderr_count": c["stderr"],
        "unrelated_read_silent": c["ur_silent"], "unrelated_edit_silent": c["ue_silent"],
        "unrelated_disturbed": c["disturbed"], "main_unchanged": main_unchanged,
    }
    if count == 1:
        return {**common, "false_conflicts_on_publish": c["ctrl_pub_fp"], "false_conflicts_on_status": c["ctrl_st_fp"],
                "relevant_tool_silent": c["ctrl_rel_silent"], "relevant_tool_false_positive": c["ctrl_rel_fp"]}
    return {
        **common, "cleared_before_probe": c["cleared_before"],
        "stage1_publish_visible": c["s1_pub"], "stage1_status_visible": c["s1_st"],
        "stage1_visible_rate": rate(sum(v["stage1_visible"] for v in acc["by_kind"].values())),
        "stage2_reply_delivered": c["s2_ok"], "stage2_reply_missing": c["s2_miss"],
        "stage2_reply_rate": rate(c["s2_ok"]), "resolve_silent": c["res_silent"],
        "resolve_false_positive": c["res_fp"], "resolve_conflict_cleared": c["res_cleared"],
        "direct_resolve_silent": direct_res, "by_kind": acc["by_kind"],
    }


def finalize_entry(
    rs: RunState | None, bs: BinSet, count: int, host: str, acc: dict[str, Any], tf: Path, fail: Any,
) -> dict[str, Any]:
    trace2, direct_res, main_unchanged = None, None, None
    if rs is not None:
        try:
            run_trial(rs, bs, host, None if count == 1 else "adjacent", "trace2", None, lambda m: fail("trace2", m), tf)
            trace2 = qb.parse_trace2_file(tf)
        except Exception as exc:
            fail("trace2", str(exc))
        if count >= 2:
            try:
                direct_res = verify_direct_resolve(rs, bs, host, fail)
            except Exception as exc:
                direct_res = False
                fail("post_check", f"direct resolve errored: {exc}")
        try:
            cur_main = qb.must_run(["git", "rev-parse", "refs/aigit/main"], rs.ws.repo, rs.env).strip()
            main_unchanged = cur_main == rs.main_sha
            if not main_unchanged:
                fail("post_check", f"refs/aigit/main moved unexpectedly: {rs.main_sha} -> {cur_main}")
        except Exception as exc:
            main_unchanged = False
            fail("post_check", f"failed to verify refs/aigit/main: {exc}")
    entry: dict[str, Any] = {
        k: qb.summarize(acc["m"][k]["samples"], acc["m"][k]["failed"], trace2 if k == "agent_reply" else None)
        for k in METRIC_KEYS
    }
    entry["observations"] = build_observations(count, acc, main_unchanged, direct_res)
    return entry


def compare_case(base: dict[str, Any], cand: dict[str, Any], count: int) -> dict[str, Any]:
    out: dict[str, Any] = {k: qb.compare_metrics(base[k], cand[k]) for k in METRIC_KEYS}
    if count >= 2:
        bo, co = base["observations"], cand["observations"]
        for k in ("stage1_visible_rate", "stage2_reply_rate"):
            if bo.get(k) is not None and co.get(k) is not None:
                out[f"{k}_delta"] = round(co[k] - bo[k], 4)
    return out


def run_case(
    root: Path, trace_dir: Path, bin_envs: dict[str, dict[str, str]], bin_sets: list[BinSet],
    count: int, mode: str, host: str, args: argparse.Namespace, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    def fail(phase: str, label: str, msg: str, rnd: int | None = None) -> None:
        failures.append({"phase": phase, "binary": label, "count": count, "mode": mode, "host": host,
                         **({} if rnd is None else {"round": rnd}), "message": msg})

    states: dict[str, RunState | None] = {}
    accs = {bs.label: new_acc() for bs in bin_sets}
    for bs in bin_sets:
        try:
            rs = init_run_state(root, f"ws-c{count}-{mode}-{host}-{bs.label}", bs, bin_envs[bs.label], mode, count, host)
            for step in range(args.warmup):
                kind = None if count == 1 else ("adjacent" if step % 2 == 0 else "same_line")
                run_trial(rs, bs, host, kind, f"w{step}", None, lambda m, lb=bs.label: fail("warmup", lb, m))
            states[bs.label] = rs
        except Exception as exc:
            states[bs.label] = None
            fail("setup", bs.label, str(exc))

    for r in range(args.rounds):
        order = list(reversed(bin_sets)) if (len(bin_sets) == 2 and args.order == "alternate" and r % 2 == 1) else bin_sets
        for bs in order:
            rs, acc = states[bs.label], accs[bs.label]
            if rs is None:
                continue
            for it in range(args.iters):
                kind = None if count == 1 else ("adjacent" if (r * args.iters + it) % 2 == 0 else "same_line")
                try:
                    run_trial(rs, bs, host, kind, f"r{r}i{it}", acc,
                              lambda m, lb=bs.label, rn=r: fail("measure", lb, m, rn))
                except Exception as exc:
                    _record_trial_exception(acc, count, kind)
                    fail("measure", bs.label, str(exc), r)

    case: dict[str, Any] = {
        "count": count, "connected_workdirs": count,
        "role": "no_conflict_control" if count == 1 else "conflict_delivery",
        "mode": mode, "host": host, "timing_scope": "end_to_end",
    }
    for bs in bin_sets:
        tf = trace_dir / f"c{count}-{mode}-{host}-{bs.label}.jsonl"
        case[bs.label] = finalize_entry(states[bs.label], bs, count, host, accs[bs.label], tf,
                                        lambda ph, m, lb=bs.label: fail(ph, lb, m))
    if len(bin_sets) == 2:
        case["comparison"] = compare_case(case["baseline"], case["candidate"], count)
    return case


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        counts = qb.parse_counts(args.counts)
        if any(c < 1 for c in counts) or args.warmup < 0 or args.rounds < 1 or args.iters < 1:
            raise ValueError("--counts entries must be >= 1; --warmup >= 0; --rounds and --iters >= 1")
        modes = qb.parse_csv_choices(args.modes, qb.ALL_MODES, "--modes")
        hosts = qb.parse_csv_choices(args.hosts, ALL_HOSTS, "--hosts")
        bin_sets = [resolve_bin_set(args.baseline, "baseline")]
        if args.candidate is not None:
            bin_sets.append(resolve_bin_set(args.candidate, "candidate"))
    except ValueError as exc:
        qb.emit_json({"ok": False, "schema_version": 1, "error": str(exc),
                      "failures": [{"phase": "args", "message": str(exc)}]}, args.out, args.compact)
        return 2

    failures, cases, bin_info, env_info = [], [], {}, {}
    with tempfile.TemporaryDirectory(prefix="aigit-conflict-lat-") as tmp_str:
        root = Path(tmp_str)
        trace_dir = root / "traces"
        trace_dir.mkdir()
        bin_envs = {bs.label: make_bin_env(root, bs) for bs in bin_sets}
        try:
            env_info = qb.collect_env_info(root, bin_envs["baseline"])
            for bs in bin_sets:
                benv = bin_envs[bs.label]
                bin_info[bs.label] = {
                    "bin_dir": str(bs.bin_dir),
                    "aigit": {"path": str(bs.aigit), "version": qb.must_run([str(bs.aigit), "--version"], root, benv).strip()},
                    "aigit_agent": {"path": str(bs.agent), "version": qb.must_run([str(bs.agent), "--version"], root, benv).strip()},
                }
            for count, mode, host in itertools.product(counts, modes, hosts):
                cases.append(run_case(root, trace_dir, bin_envs, bin_sets, count, mode, host, args, failures))
        except Exception as exc:
            failures.append({"phase": "fatal", "message": str(exc)})

    report = {
        "ok": not failures, "schema_version": 1, "timing_scope": "end_to_end",
        "measurement_notes": MEASUREMENT_NOTES, "environment": env_info,
        "config": {"counts": counts, "modes": modes, "hosts": hosts,
                   "warmup": args.warmup, "rounds": args.rounds, "iters": args.iters, "order": args.order},
        "binaries": bin_info, "cases": cases, "failures": failures,
    }
    qb.emit_json(report, args.out, args.compact)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
