#!/usr/bin/env python3
"""Black-box parallel collaboration benchmark for aigit workdir actions."""
from __future__ import annotations

import argparse, collections, importlib.util, itertools, json, os, sys, tempfile, threading, time
from pathlib import Path

_BENCH_DIR = Path(__file__).resolve().parent
sys.path = [p for p in sys.path if Path(p or ".").resolve() != _BENCH_DIR]  # avoid shadowing stdlib queue

from concurrent.futures import ThreadPoolExecutor
from typing import Any, NamedTuple

_SPEC = importlib.util.spec_from_file_location("bench_queue", _BENCH_DIR / "queue.py")
assert _SPEC and _SPEC.loader
qb: Any = importlib.util.module_from_spec(_SPEC)
sys.modules["bench_queue"] = qb
sys.dont_write_bytecode = True
_SPEC.loader.exec_module(qb)

ALL_SCENARIOS = ("publish_path_seq", "publish_path_conc", "conflict_visibility", "hold_release_catchup")
BASE_SHARED = [f"line {i:02d}" for i in range(1, 11)]
FIXED_DATE = "2026-12-12T00:00:00Z"
MEASUREMENT_NOTES = [
    "All latencies are end-to-end wall-clock ms (timing_scope='end_to_end'); no lock probes or internal DB reads.",
    "publish_path_seq cycles sequentially across N workdirs; publish_path_conc runs N-way concurrent waves (Barrier + ThreadPoolExecutor).",
    "Two-party scenarios use connected_workdirs=max(2, count) with extra workdirs kept connected/active in the center.",
    "conflict_visibility times 2nd-party `publish --path` and peer `status --no-plugins` without starting plugins or hosts.",
    "hold_release_catchup caps warmup at 1 trial, asserts main never advances after last `hold --release`, and reports baseline not_caught_up as an observation.",
    "GIT_TRACE2_EVENT counts come from separate single-run probes outside timed rounds.",
]

class Workspace(NamedTuple):
    repo: Path
    workdirs: list[Path]
    expected: dict[int, str]

def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Black-box parallel collaboration benchmark for aigit.")
    for name, kw in (
        ("baseline", {"help": "Absolute path to baseline aigit binary."}),
        ("candidate", {"nargs": "?", "default": None, "help": "Optional comparison aigit binary."}),
        ("--counts", {"default": "1,8,16"}), ("--modes", {"default": "lib,no_lib"}),
        ("--scenarios", {"default": ",".join(ALL_SCENARIOS)}),
        ("--warmup", {"type": int, "default": 5}), ("--rounds", {"type": int, "default": 5}),
        ("--iters", {"type": int, "default": 20}), ("--order", {"choices": ("alternate", "fixed"), "default": "alternate"}),
        ("--out", {"default": None}), ("--compact", {"action": "store_true"}),
    ):
        ap.add_argument(name, **kw)
    return ap.parse_args(argv)

def executable(directory: Path, label: str, name: str) -> Path:
    path = directory / name
    if os.name == "nt" and not path.is_file():
        path = directory / f"{name}.exe"
    return qb.validate_binary(str(path), label)


def make_bin_env(root: Path, label: str, aigit: Path) -> dict[str, str]:
    """Keep the tested CLI and its helpers on the same side of a comparison."""
    home, tmp_dir = root / f"home-{label}", root / f"tmp-{label}"
    for directory in (home / ".config", tmp_dir):
        directory.mkdir(parents=True, exist_ok=True)
    gitconfig = home / ".gitconfig"
    if not gitconfig.exists():
        gitconfig.write_text("", encoding="utf-8")
    env = qb.make_env(home, gitconfig, tmp_dir)
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["PATH"] = f"{aigit.parent}{os.pathsep}{env['PATH']}"
    env["AIGIT_EXE"] = str(aigit)
    return env


def mode_env(base: dict[str, str], mode: str, no_runner: bool = False) -> dict[str, str]:
    return {**base, **({"AIGIT_NO_LIB": "1"} if mode == "no_lib" else {}), **({"AIGIT_NO_RUNNER": "1"} if no_runner else {})}

def aigit_json(bpath: Path, cwd: Path, env: dict[str, str], *args: str) -> tuple[int, dict[str, Any] | None, str, float]:
    rc, out, err, ms = qb.run_cmd([str(bpath), *args, "--json"], cwd, env)
    try:
        return rc, (json.loads(out) if out.strip() else None), err.strip(), ms
    except json.JSONDecodeError:
        return rc, None, err.strip(), ms

def must_json(bpath: Path, cwd: Path, env: dict[str, str], *args: str) -> tuple[dict[str, Any], float]:
    rc, data, err, ms = aigit_json(bpath, cwd, env, *args)
    if rc != 0 or not isinstance(data, dict):
        raise RuntimeError(f"aigit {' '.join(args)} failed rc={rc}: {err}")
    return data, ms

def settle_queue_run(bpath: Path, repo: Path, env: dict[str, str]) -> dict[str, Any]:
    for _ in range(200):
        data, _ = must_json(bpath, repo, env, "queue", "run")
        if not data.get("running", False):
            return data
        time.sleep(0.01)
    raise RuntimeError("queue run stayed running after 200 retries")

def write_wd(ws: Workspace, idx: int, text: str) -> str:
    ws.expected[idx], rel = text, f"w{idx:02d}.txt"
    (ws.workdirs[idx] / rel).write_text(text, encoding="utf-8")
    return rel

def write_shared(wd: Path, idx: int, value: str) -> None:
    (wd / "shared.txt").write_text("\n".join([*BASE_SHARED[:idx], value, *BASE_SHARED[idx + 1:]]) + "\n", encoding="utf-8")

def has_conflict(data: dict[str, Any] | None, path: str, peer_id: str | None) -> bool:
    return any(isinstance(c, dict) and path in (c.get("paths") or []) and (peer_id is None or c.get("with") == peer_id)
               for c in (((data or {}).get("status") or {}).get("conflicts") or []))

def summarize_tput(samples: list[float], failed: int, wall_s: float, trace2: dict[str, Any] | None) -> dict[str, Any]:
    return {**qb.summarize(samples, failed, trace2),
            "throughput_ops_per_sec": round(len(samples) / wall_s, 3) if samples and wall_s > 0 else None}

def make_workspace(root: Path, tag: str, bpath: Path, base_env: dict[str, str], mode: str, n: int) -> Workspace:
    ws_dir, repo = root / tag, root / tag / "repo"
    repo.mkdir(parents=True)
    env, setup_env = mode_env(base_env, mode), mode_env(base_env, mode, no_runner=True)
    qb.must_run(["git", "init", "-q", "--object-format=sha1", "-b", "main"], repo, base_env)
    qb.must_run(["git", "config", "user.name", "bench"], repo, base_env)
    qb.must_run(["git", "config", "user.email", "bench@example.invalid"], repo, base_env)
    for name, body in {"shared.txt": "\n".join(BASE_SHARED) + "\n", "peer_hold.txt": "init\n",
                       **{f"w{i:02d}.txt": f"init {i}\n" for i in range(n)}}.items():
        (repo / name).write_text(body, encoding="utf-8")
    qb.must_run(["git", "add", "-A"], repo, base_env)
    qb.must_run(["git", "commit", "-qm", "init"], repo, dict(base_env, GIT_AUTHOR_DATE=FIXED_DATE, GIT_COMMITTER_DATE=FIXED_DATE))
    must_json(bpath, repo, setup_env, "init")
    workdirs = [ws_dir / f"w{i:02d}" for i in range(n)]
    for w in workdirs:
        must_json(bpath, repo, setup_env, "connect", str(w))
    settle_queue_run(bpath, repo, env)
    return Workspace(repo, workdirs, {i: f"init {i}\n" for i in range(n)})

def run_publish_round(
    ws: Workspace, bpath: Path, env: dict[str, str], r: int, iters: int, concurrent: bool,
    acc: dict[str, Any], fail: Any,
) -> None:
    n = len(ws.workdirs)
    def record(idx: int, rc: int, data: dict[str, Any] | None, err: str, ms: float) -> None:
        if rc != 0 or not isinstance(data, dict) or not qb.is_hex40(data.get("published")):
            acc["failed"] += 1
            fail("measure", f"w{idx:02d} rc={rc} err={err!r}", r)
            return
        k = str(data.get("snapshot") or "unknown")
        acc["snaps"][k] = acc["snaps"].get(k, 0) + 1
        acc["samples"].append(ms)
        if not concurrent:
            acc["wall_s"] += ms / 1000.0
    if not concurrent:
        for it in range(iters):
            idx = it % n
            rel = write_wd(ws, idx, f"seq r{r} i{it} w{idx}\n")
            record(idx, *aigit_json(bpath, ws.workdirs[idx], env, "publish", "--path", rel))
        return
    for wv in range(max(1, (iters + n - 1) // n)):
        rels = [write_wd(ws, idx, f"conc r{r} wv{wv} w{idx}\n") for idx in range(n)]
        t_start: list[float] = []
        bar = threading.Barrier(n, action=lambda: t_start.append(time.perf_counter()))
        def worker(idx: int) -> tuple[int, int, dict[str, Any] | None, str, float]:
            bar.wait()
            return (idx, *aigit_json(bpath, ws.workdirs[idx], env, "publish", "--path", rels[idx]))
        with ThreadPoolExecutor(max_workers=n) as ex:
            results = list(ex.map(worker, range(n)))
        acc["wall_s"] += time.perf_counter() - t_start[0]
        for res in results:
            record(*res)

def step_conflict_probe(
    ws: Workspace, bpath: Path, env: dict[str, str], kind: str, tag: str, trace_file: Path | None = None,
) -> dict[str, Any]:
    w0, w1 = ws.workdirs[0], ws.workdirs[1]
    write_shared(w1, 9, f"clr-{tag}")
    d_c, _ = must_json(bpath, w1, env, "publish", "--path", "shared.txt")
    write_shared(w0, 3 if kind == "adjacent" else 4, f"A-{kind}-{tag}")
    d0, _ = must_json(bpath, w0, env, "publish", "--path", "shared.txt")
    w0_id = ((d0.get("status") or {}).get("change") or {}).get("id")
    write_shared(w1, 4, f"B-{kind}-{tag}")
    pub_env = env if trace_file is None else dict(env, GIT_TRACE2_EVENT=str(trace_file))
    d1, pub_ms = must_json(bpath, w1, pub_env, "publish", "--path", "shared.txt")
    if not qb.is_hex40(d1.get("published")):
        raise RuntimeError(f"second publish missing commit sha: {d1.get('published')!r}")
    w1_id = ((d1.get("status") or {}).get("change") or {}).get("id")
    d2, st_ms = must_json(bpath, w0, env, "status", "--no-plugins")
    return {"kind": kind, "cleared": not has_conflict(d_c, "shared.txt", None), "pub_ms": pub_ms, "st_ms": st_ms,
            "vis_pub": has_conflict(d1, "shared.txt", w0_id), "vis_peer": has_conflict(d2, "shared.txt", w1_id),
            "warned": bool(d1.get("warnings") or d2.get("warnings"))}

def step_hold_trial(
    ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, tag: str, trace_file: Path | None = None,
) -> dict[str, Any]:
    w0, w1 = ws.workdirs[0], ws.workdirs[1]
    env, norun = mode_env(base_env, mode), mode_env(base_env, mode, no_runner=True)
    read_peer = lambda wd: (wd / "peer_hold.txt").read_text(encoding="utf-8")
    for key in ("bench-a", "bench-b"):
        must_json(bpath, w0, env, "hold", key, "--for", "600")
    expected = f"peer-{tag}\n"
    (w1 / "peer_hold.txt").write_text(expected, encoding="utf-8")
    d_l, _ = must_json(bpath, w1, norun, "land", "-m", f"peer {tag}")
    target = (d_l.get("work") or {}).get("main")
    if (d_l.get("entry") or {}).get("state") != "landed" or not qb.is_hex40(target):
        raise RuntimeError(f"peer land did not land cleanly: {d_l.get('entry')}")
    settle_queue_run(bpath, ws.repo, env)
    stayed_held = read_peer(w0) != expected
    idle_ok = None if len(ws.workdirs) < 3 else (read_peer(ws.workdirs[2]) == expected)
    if must_json(bpath, w0, env, "hold", "--release", "bench-a")[0].get("held") is not True:
        raise RuntimeError("expected held=true after releasing first hold")
    aigit_json(bpath, w0, env, "publish", "--catch-up")
    stayed_partial = read_peer(w0) != expected
    if must_json(bpath, w0, env, "hold", "--release", "bench-b")[0].get("held") is not False:
        raise RuntimeError("expected held=false after releasing last hold")
    cu_env = env if trace_file is None else dict(env, GIT_TRACE2_EVENT=str(trace_file))
    rc_cu, d_cu, err_cu, cu_ms = aigit_json(bpath, w0, cu_env, "publish", "--catch-up")
    if not isinstance(d_cu, dict):
        raise RuntimeError(f"publish --catch-up non-JSON rc={rc_cu}: {err_cu}")
    at_target = lambda d: (d.get("main") == target and d.get("base") == target
                           and d.get("behind") is False and read_peer(w0) == expected)
    masked, caught_pub, caught_qrun = (isinstance(d_cu.get("main"), str) and d_cu.get("main") != target), (rc_cu == 0 and at_target(d_cu)), False
    reason = (d_cu.get("catch_up_error") or (d_cu.get("error") if rc_cu != 0 else None)
              or ("blocked:" + ",".join(d_cu["catch_up_blocked"]) if d_cu.get("catch_up_blocked") else None))
    if not caught_pub:
        settle_queue_run(bpath, ws.repo, env)
        d_s, _ = must_json(bpath, w0, env, "status", "--no-plugins")
        masked, caught_qrun = masked or (d_s.get("main") != target), at_target(d_s)
        if not caught_qrun:
            must_json(bpath, w0, norun, "sync")
    return {"cu_ms": cu_ms, "stayed_held": stayed_held, "idle_ok": idle_ok, "stayed_partial": stayed_partial,
            "caught_pub": caught_pub, "caught_qrun": caught_qrun, "masked": masked, "reason": reason}

def prep_workspace(ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, scenario: str, warmup: int) -> None:
    env = mode_env(base_env, mode)
    if scenario.startswith("publish_path_"):
        for i in range(len(ws.workdirs)):
            must_json(bpath, ws.workdirs[i], env, "publish", "--path", write_wd(ws, i, f"seed {i}\n"))
        for step in range(warmup):
            i = step % len(ws.workdirs)
            must_json(bpath, ws.workdirs[i], env, "publish", "--path", write_wd(ws, i, f"warm {step} {i}\n"))
    elif scenario == "conflict_visibility":
        for i in range(2, len(ws.workdirs)):
            must_json(bpath, ws.workdirs[i], env, "publish", "--path", write_wd(ws, i, f"bg-open {i}\n"))
        for idx, line, val in ((0, 0, "seed-A"), (1, 9, "seed-B")):
            write_shared(ws.workdirs[idx], line, val)
            must_json(bpath, ws.workdirs[idx], env, "publish", "--path", "shared.txt")
        for step in range(warmup):
            step_conflict_probe(ws, bpath, env, "adjacent" if step % 2 == 0 else "same_line", f"w{step}")
    elif warmup > 0:
        step_hold_trial(ws, bpath, base_env, mode, "warm0")

def build_observations(scenario: str, acc: dict[str, Any], intact: bool | None) -> dict[str, Any]:
    if scenario.startswith("publish_path_"):
        return {"snapshot_modes": acc["snaps"], "content_intact": intact}
    if scenario == "conflict_visibility":
        probes = acc["probes"]
        by_kind = {}
        for k in ("adjacent", "same_line"):
            ps = [p for p in probes if p["kind"] == k]
            both = sum(p["vis_pub"] and p["vis_peer"] for p in ps)
            by_kind[k] = {"probes": len(ps), "visible_on_publish": sum(p["vis_pub"] for p in ps),
                          "visible_on_peer_status": sum(p["vis_peer"] for p in ps),
                          "visible_both": both, "visible_rate": round(both / len(ps), 4) if ps else None}
        return {"total_probes": len(probes), "cleared_before_probe": sum(p["cleared"] for p in probes),
                "warning_count": sum(p["warned"] for p in probes), **by_kind,
                "overall_visible_rate": round(sum(v["visible_both"] for v in by_kind.values()) / len(probes), 4) if probes else None}
    trials, n_tr = acc["trials"], len(acc["trials"])
    c_pub, c_qr = sum(t["caught_pub"] for t in trials), sum(t["caught_qrun"] for t in trials)
    reasons = dict(collections.Counter(t["reason"] for t in trials if t["reason"]))
    return {
        "trials": n_tr, "stayed_behind_while_held": sum(t["stayed_held"] for t in trials),
        "idle_peers_caught_up": sum(t["idle_ok"] for t in trials) if any(t["idle_ok"] is not None for t in trials) else None,
        "stayed_behind_after_first_release": sum(t["stayed_partial"] for t in trials),
        "caught_up_on_publish_catch_up": c_pub, "caught_up_on_publish_catch_up_rate": round(c_pub / n_tr, 4) if n_tr else None,
        "caught_up_on_queue_run": c_qr, "caught_up_without_next_landing": c_pub + c_qr,
        "caught_up_rate": round((c_pub + c_qr) / n_tr, 4) if n_tr else None,
        "not_caught_up": n_tr - c_pub - c_qr, "masked_by_next_landing": sum(t["masked"] for t in trials),
        "blocked_reasons": reasons,
    }

def compare_case(base: dict[str, Any], cand: dict[str, Any], scenario: str) -> dict[str, Any] | None:
    comp = qb.compare_metrics(base, cand)
    if comp is None:
        return None
    bt, ct = base.get("throughput_ops_per_sec"), cand.get("throughput_ops_per_sec")
    if bt and ct:
        comp.update({"throughput_delta_ops_per_sec": round(ct - bt, 3), "throughput_delta_pct": round(((ct - bt) / bt) * 100.0, 2)})
    bo, co = base.get("observations") or {}, cand.get("observations") or {}
    keys = (("overall_visible_rate",) if scenario == "conflict_visibility"
            else ("caught_up_on_publish_catch_up_rate", "caught_up_rate") if scenario == "hold_release_catchup" else ())
    comp.update({f"{k}_delta": round(co[k] - bo[k], 4) for k in keys if bo.get(k) is not None and co.get(k) is not None})
    return comp

def measure_round(
    ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, scenario: str,
    r: int, iters: int, acc: dict[str, Any], fail: Any,
) -> None:
    env = mode_env(base_env, mode)
    if scenario.startswith("publish_path_"):
        run_publish_round(ws, bpath, env, r, iters, scenario == "publish_path_conc", acc, fail)
        return
    for it in range(iters):
        try:
            if scenario == "conflict_visibility":
                res = step_conflict_probe(ws, bpath, env, "adjacent" if (r * iters + it) % 2 == 0 else "same_line", f"r{r}i{it}")
                acc["samples"].append(res["pub_ms"])
                acc["st_samples"].append(res["st_ms"])
                acc["e2e_samples"].append(res["pub_ms"] + res["st_ms"])
                acc["wall_s"] += res["pub_ms"] / 1000.0
                acc["probes"].append(res)
            else:
                res = step_hold_trial(ws, bpath, base_env, mode, f"r{r}i{it}")
                acc["samples"].append(res["cu_ms"])
                acc["wall_s"] += res["cu_ms"] / 1000.0
                acc["trials"].append(res)
                if res["masked"]:
                    fail("invariant", "main advanced after hold --release (masked)", r)
        except RuntimeError as exc:
            acc["failed"] += 1
            fail("measure", str(exc), r)

def finalize_entry(
    ws: Workspace, bpath: Path, base_env: dict[str, str], mode: str, scenario: str,
    acc: dict[str, Any], tf: Path, fail: Any,
) -> dict[str, Any]:
    env, intact, trace2 = mode_env(base_env, mode), None, None
    if scenario.startswith("publish_path_"):
        intact = all((ws.workdirs[i] / f"w{i:02d}.txt").read_text(encoding="utf-8") == ws.expected[i] for i in range(len(ws.workdirs)))
        if not intact:
            fail("post_check", "workdir file content drifted unexpectedly")
    try:
        if scenario.startswith("publish_path_"):
            d, _ = must_json(bpath, ws.workdirs[0], dict(env, GIT_TRACE2_EVENT=str(tf)), "publish", "--path", write_wd(ws, 0, "trace2-probe\n"))
            if not qb.is_hex40(d.get("published")):
                raise RuntimeError("trace2 publish missing commit sha")
        elif scenario == "conflict_visibility":
            step_conflict_probe(ws, bpath, env, "adjacent", "trace2", tf)
        else:
            step_hold_trial(ws, bpath, base_env, mode, "trace2", tf)
        trace2 = qb.parse_trace2_file(tf)
    except RuntimeError as exc:
        fail("trace2", str(exc))
    entry = summarize_tput(acc["samples"], acc["failed"], acc["wall_s"], trace2)
    if scenario == "conflict_visibility":
        entry["peer_status"] = summarize_tput(acc["st_samples"], acc["failed"], sum(acc["st_samples"]) / 1000.0, None)
        entry["end_to_end_visible"] = summarize_tput(acc["e2e_samples"], acc["failed"], sum(acc["e2e_samples"]) / 1000.0, None)
    entry["observations"] = build_observations(scenario, acc, intact)
    return entry

def run_case(
    root: Path, trace_dir: Path, base_env: dict[str, str], binaries: list[tuple[str, Path]],
    count: int, mode: str, scenario: str, args: argparse.Namespace, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    eff_n, workspaces = (count if scenario.startswith("publish_path_") else max(2, count)), {}
    def fail(phase: str, label: str, msg: str, rnd: int | None = None) -> None:
        failures.append({"phase": phase, "binary": label, "count": count, "mode": mode, "scenario": scenario,
                         **({} if rnd is None else {"round": rnd}), "message": msg})
    for label, bpath in binaries:
        ws = make_workspace(root, f"ws-c{count}-{mode}-{scenario}-{label}", bpath, base_env, mode, eff_n)
        try:
            prep_workspace(ws, bpath, base_env, mode, scenario, args.warmup)
        except RuntimeError as exc:
            fail("warmup", label, str(exc))
        workspaces[label] = ws
    st = {lb: {"samples": [], "wall_s": 0.0, "failed": 0, "snaps": {}, "st_samples": [], "e2e_samples": [],
               "probes": [], "trials": []} for lb, _ in binaries}
    for r in range(args.rounds):
        order = list(reversed(binaries)) if (len(binaries) == 2 and args.order == "alternate" and r % 2 == 1) else binaries
        for label, bpath in order:
            measure_round(workspaces[label], bpath, base_env, mode, scenario, r, args.iters, st[label],
                          lambda ph, m, rnd=None, lb=label: fail(ph, lb, m, rnd))
    case: dict[str, Any] = {
        "count": count, "connected_workdirs": eff_n, "mode": mode, "scenario": scenario,
        "execution": {"publish_path_seq": "sequential", "publish_path_conc": "concurrent"}.get(scenario, "two_party_sequential"),
        "timing_scope": "end_to_end",
    }
    for label, bpath in binaries:
        case[label] = finalize_entry(workspaces[label], bpath, base_env, mode, scenario, st[label],
                                     trace_dir / f"c{count}-{mode}-{scenario}-{label}.jsonl",
                                     lambda ph, m, lb=label: fail(ph, lb, m))
    if len(binaries) == 2:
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
        binaries = [("baseline", qb.validate_binary(args.baseline, "baseline"))]
        if args.candidate is not None:
            binaries.append(("candidate", qb.validate_binary(args.candidate, "candidate")))
    except ValueError as exc:
        qb.emit_json({"ok": False, "schema_version": 1, "error": str(exc),
                      "failures": [{"phase": "args", "message": str(exc)}]}, args.out, args.compact)
        return 2
    failures, cases, bin_info, env_info = [], [], {}, {}
    with tempfile.TemporaryDirectory(prefix="aigit-collab-bench-") as tmp_str:
        root = Path(tmp_str)
        home, tmp_dir, trace_dir = root / "home", root / "tmp", root / "traces"
        for d in (home / ".config", tmp_dir, trace_dir):
            d.mkdir(parents=True)
        (home / ".gitconfig").write_text("", encoding="utf-8")
        base_env = dict(qb.make_env(home, home / ".gitconfig", tmp_dir), GIT_TERMINAL_PROMPT="0")
        try:
            env_info = qb.collect_env_info(root, base_env)
            bin_info = {lb: {"path": str(bp), "version": qb.must_run([str(bp), "--version"], root, base_env).strip()}
                        for lb, bp in binaries}
            for count, mode, scenario in itertools.product(counts, modes, scenarios):
                cases.append(run_case(root, trace_dir, base_env, binaries, count, mode, scenario, args, failures))
        except Exception as exc:
            failures.append({"phase": "fatal", "message": str(exc)})
    report = {"ok": not failures, "schema_version": 1, "timing_scope": "end_to_end",
              "measurement_notes": MEASUREMENT_NOTES, "environment": env_info,
              "config": {"counts": counts, "modes": modes, "scenarios": scenarios,
                         "warmup": args.warmup, "rounds": args.rounds, "iters": args.iters, "order": args.order},
              "binaries": bin_info, "cases": cases, "failures": failures}
    qb.emit_json(report, args.out, args.compact)
    return 0 if report["ok"] else 1

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
