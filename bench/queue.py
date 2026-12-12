#!/usr/bin/env python3
"""Reproducible warm queue-read hot-path benchmark for aigit.

Constructs 0, 1, 32 real pending queue candidates using real git and aigit
CLI/JSON commands inside an isolated temporary repository and HOME, then
measures warm queue-read latency and separate GIT_TRACE2_EVENT git/merge-tree
counts for one (baseline) or two (baseline + candidate) absolute aigit paths.
"""
from __future__ import annotations

import argparse, json, math, os, platform, shutil, statistics, subprocess, sys, tempfile, time
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

PROTOCOL = 2
ALL_MODES = ("lib", "no_lib")
ALL_WORKLOADS = ("queue_ls", "request_queue", "stream_queue")
QUEUE_REQ_LINE = json.dumps({"protocol": PROTOCOL, "op": "queue"}, separators=(",", ":")) + "\n"
PRE_LAND_CHECK = "bench-hold"
MEASUREMENT_NOTES = [
    "All latency numbers are end-to-end wall-clock milliseconds (timing_scope='end_to_end').",
    "Actual queue.lock hold time is not directly instrumented without modifying the kernel; "
    "external flock polling is avoided because op=queue uses non-blocking try_take_lock and "
    "probing the lock could cause aigit to skip pass_locked.",
    "stream_queue keeps one persistent `aigit request --stream` process per round (with per-line "
    "Store::done cache reset) as the closest end-to-end proxy for warm kernel queue reads.",
    "GIT_TRACE2_EVENT counts are collected in separate single-run probes outside timed rounds.",
]


@dataclass
class TemplateState:
    repo_dir: Path
    base_sha: str
    main_sha: str
    aigit_refs: str
    count: int
    expected_snapshot: list[dict[str, Any]]


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Benchmark aigit kernel queue-read hot path.")
    ap.add_argument("baseline", help="Absolute path to baseline aigit binary.")
    ap.add_argument("candidate", nargs="?", default=None, help="Optional comparison aigit binary.")
    ap.add_argument("--counts", default="0,1,32", help="Comma-separated candidate counts.")
    ap.add_argument("--modes", default="lib,no_lib", help="Comma-separated modes: lib,no_lib.")
    ap.add_argument("--workloads", default="queue_ls,request_queue,stream_queue")
    ap.add_argument("--warmup", type=int, default=5)
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--iters", type=int, default=20)
    ap.add_argument("--order", choices=("alternate", "fixed"), default="alternate")
    ap.add_argument("--out", default=None, help="Optional file path to write JSON report.")
    ap.add_argument("--compact", action="store_true", help="Emit single-line JSON.")
    return ap.parse_args(argv)


def parse_csv_choices(raw: str, allowed: tuple[str, ...], flag: str) -> list[str]:
    items = [p.strip() for p in raw.split(",") if p.strip()]
    if not items:
        raise ValueError(f"{flag} must not be empty")
    seen: list[str] = []
    for item in items:
        if item not in allowed:
            raise ValueError(f"unsupported value {item!r} in {flag}; allowed: {','.join(allowed)}")
        if item not in seen:
            seen.append(item)
    return seen


def parse_counts(raw: str) -> list[int]:
    items = [p.strip() for p in raw.split(",") if p.strip()]
    if not items:
        raise ValueError("--counts must not be empty")
    counts: list[int] = []
    for item in items:
        val = int(item)
        if val < 0:
            raise ValueError(f"--counts entries must be >= 0, got {val}")
        if val not in counts:
            counts.append(val)
    return counts


def validate_binary(path_str: str, label: str) -> Path:
    if not os.path.isabs(path_str):
        raise ValueError(f"{label} binary path must be absolute: {path_str!r}")
    p = Path(path_str)
    if not p.is_file():
        raise ValueError(f"{label} binary not found: {p}")
    if not os.access(p, os.X_OK):
        raise ValueError(f"{label} binary is not executable: {p}")
    return p


def make_env(home: Path, gitconfig: Path, tmp_dir: Path) -> dict[str, str]:
    env: dict[str, str] = {
        "PATH": os.environ.get("PATH", ""), "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"), "TMPDIR": str(tmp_dir),
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": str(gitconfig), "LC_ALL": "C",
    }
    for k in ("SYSTEMROOT", "COMSPEC", "PATHEXT"):
        if k in os.environ:
            env[k] = os.environ[k]
    return env


def run_cmd(cmd: list[str], cwd: Path, env: dict[str, str], stdin: str | None = None) -> tuple[int, str, str, float]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd, cwd=str(cwd), env=env, input=stdin, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
    )
    return proc.returncode, proc.stdout, proc.stderr, (time.perf_counter() - t0) * 1000.0


def must_run(cmd: list[str], cwd: Path, env: dict[str, str], stdin: str | None = None) -> str:
    code, out, err, _ = run_cmd(cmd, cwd, env, stdin)
    if code != 0:
        raise RuntimeError(f"command failed (rc={code}): {cmd}\nstdout={out.strip()}\nstderr={err.strip()}")
    return out


def run_request(bin_path: Path, cwd: Path, env: dict[str, str], payload: dict[str, Any]) -> dict[str, Any]:
    req = {"protocol": PROTOCOL, **payload}
    out = must_run([str(bin_path), "request"], cwd, dict(env, AIGIT_NO_RUNNER="1"), json.dumps(req) + "\n")
    data = json.loads(out)
    if not data.get("ok", False):
        raise RuntimeError(f"aigit request failed: {req} -> {data}")
    return data


def is_hex40(val: Any) -> bool:
    return isinstance(val, str) and len(val) == 40 and all(c in "0123456789abcdef" for c in val)


def extract_snapshot(data: dict[str, Any], expected_count: int, main_sha: str) -> list[dict[str, Any]]:
    if not data.get("ok", False):
        raise ValueError(f"response ok is not true: {data}")
    entries = data.get("entries")
    if not isinstance(entries, list) or len(entries) != expected_count:
        got = len(entries) if isinstance(entries, list) else type(entries).__name__
        raise ValueError(f"expected {expected_count} entries, got {got}")
    snap: list[dict[str, Any]] = []
    for item in entries:
        cand = item.get("candidate")
        if not is_hex40(cand):
            raise ValueError(f"entry {item.get('entry')} missing exact candidate SHA: {cand!r}")
        if item.get("main") != main_sha:
            raise ValueError(f"entry {item.get('entry')} main={item.get('main')} != {main_sha}")
        if item.get("state") != "waiting":
            raise ValueError(f"entry {item.get('entry')} unexpected state={item.get('state')!r}")
        snap.append({k: item.get(k) for k in ("entry", "change", "version", "candidate", "attempts", "state")})
    return snap


def verify_response(raw_stdout: str, expected: list[dict[str, Any]], main_sha: str) -> str | None:
    try:
        actual = extract_snapshot(json.loads(raw_stdout), len(expected), main_sha)
    except Exception as exc:
        return f"invalid response: {exc}"
    if actual != expected:
        return f"queue snapshot drifted: expected {expected[:2]}..., got {actual[:2]}..."
    return None


def read_aigit_refs(repo: Path, env: dict[str, str]) -> str:
    return must_run(["git", "for-each-ref", "--format=%(refname) %(objectname)", "refs/aigit/"], repo, env).strip()


def verify_repo_state(repo: Path, env: dict[str, str], main_sha: str, expected_refs: str) -> str | None:
    try:
        aigit_main = must_run(["git", "rev-parse", "refs/aigit/main"], repo, env).strip()
        branch_main = must_run(["git", "rev-parse", "refs/heads/main"], repo, env).strip()
        status = must_run(["git", "status", "--porcelain"], repo, env).strip()
        refs = read_aigit_refs(repo, env)
    except Exception as exc:
        return f"repo state check failed: {exc}"
    if aigit_main != main_sha:
        return f"refs/aigit/main drifted: {aigit_main} != {main_sha}"
    if branch_main != main_sha:
        return f"refs/heads/main drifted: {branch_main} != {main_sha}"
    if refs != expected_refs:
        return "refs/aigit/* drifted during read"
    if status:
        return f"working tree dirtied: {status!r}"
    if (repo / ".git" / "aigit" / "queue.log").exists():
        return "unexpected background queue.log created during read"
    return None


def setup_template_repo(root: Path, base_env: dict[str, str], baseline_bin: Path, count: int) -> TemplateState:
    repo = root / f"tpl-{count}"
    repo.mkdir(parents=True)
    must_run(["git", "init", "-q", "--object-format=sha1", "-b", "main"], repo, base_env)
    for key, val in (("user.name", "bench"), ("user.email", "bench@example.invalid"),
                     ("aigit.reaskAfter", "0"), ("aigit.preLand", PRE_LAND_CHECK)):
        must_run(["git", "config", key, val], repo, base_env)

    (repo / "base.txt").write_text("base\n", encoding="utf-8")
    (repo / "trunk.txt").write_text("line 1\nline 2\nline 3\n", encoding="utf-8")
    must_run(["git", "add", "-A"], repo, base_env)
    must_run(["git", "commit", "-qm", "init"], repo, base_env)
    base_sha = must_run(["git", "rev-parse", "HEAD"], repo, base_env).strip()

    # Advance main by one commit so candidates based on base_sha require a real 3-way merge.
    (repo / "trunk.txt").write_text("line 1\nline 2 on trunk\nline 3\n", encoding="utf-8")
    must_run(["git", "add", "trunk.txt"], repo, base_env)
    must_run(["git", "commit", "-qm", "trunk advance"], repo, base_env)
    main_sha = must_run(["git", "rev-parse", "HEAD"], repo, base_env).strip()
    if main_sha == base_sha:
        raise RuntimeError("expected main_sha != base_sha")

    setup_env = dict(base_env, AIGIT_NO_RUNNER="1")
    must_run([str(baseline_bin), "init", "--json"], repo, setup_env)
    must_run([str(baseline_bin), "queue", "run", "--json"], repo, setup_env)

    tmp_index = root / f"index-{count}"
    idx_env = dict(base_env, GIT_INDEX_FILE=str(tmp_index))
    for i in range(count):
        cid = f"{i + 1:032x}"
        must_run(["git", "read-tree", base_sha], repo, idx_env)
        blob = must_run(["git", "hash-object", "-w", "--stdin"], repo, base_env, f"candidate {i}\n").strip()
        must_run(["git", "update-index", "--add", "--cacheinfo", f"100644,{blob},cand_{i:03d}.txt"], repo, idx_env)
        tree = must_run(["git", "write-tree"], repo, idx_env).strip()
        ver = must_run(["git", "commit-tree", tree, "-p", base_sha], repo, base_env,
                       f"candidate {i}\n\nAigit-Change: {cid}\n").strip()
        run_request(baseline_bin, repo, base_env, {"op": "publish", "change": cid, "commit": ver})
        enq = run_request(baseline_bin, repo, base_env, {"op": "enqueue", "change": cid, "version": ver})
        cand = enq.get("candidate")
        if not is_hex40(cand):
            raise RuntimeError(f"enqueue did not produce exact candidate for {cid}: {enq}")
        verd = run_request(baseline_bin, repo, base_env,
                           {"op": "verdict", "by": PRE_LAND_CHECK, "commit": cand, "decision": "pending"})
        if not verd.get("used", False):
            raise RuntimeError(f"pending verdict was not used for {cand}: {verd}")
    if tmp_index.exists():
        tmp_index.unlink()

    # Poll twice with ordinary CLI read to verify stability (no candidate churn, no runner kick).
    snap1 = extract_snapshot(json.loads(must_run([str(baseline_bin), "queue", "ls", "--json"], repo, base_env)),
                             count, main_sha)
    snap2 = extract_snapshot(json.loads(must_run([str(baseline_bin), "queue", "ls", "--json"], repo, base_env)),
                             count, main_sha)
    if snap1 != snap2:
        raise RuntimeError(f"repeated polling changed queue state: {snap1[:2]} vs {snap2[:2]}")
    aigit_refs = read_aigit_refs(repo, base_env)
    err = verify_repo_state(repo, base_env, main_sha, aigit_refs)
    if err:
        raise RuntimeError(f"template repo verification failed: {err}")
    return TemplateState(repo, base_sha, main_sha, aigit_refs, count, snap1)


def workload_env(base_env: dict[str, str], mode: str, workload: str) -> dict[str, str]:
    env = dict(base_env)
    if mode == "no_lib":
        env["AIGIT_NO_LIB"] = "1"
    if workload in ("request_queue", "stream_queue"):
        env["AIGIT_NO_RUNNER"] = "1"
    return env


def run_single_shot_iters(
    bin_path: Path, repo: Path, env: dict[str, str], workload: str, iters: int,
    expected: list[dict[str, Any]], main_sha: str,
) -> tuple[list[float], list[str]]:
    cmd = [str(bin_path), "queue", "ls", "--json"] if workload == "queue_ls" else [str(bin_path), "request"]
    stdin = None if workload == "queue_ls" else QUEUE_REQ_LINE
    samples: list[float] = []
    errors: list[str] = []
    for _ in range(iters):
        code, out, err, elapsed_ms = run_cmd(cmd, repo, env, stdin)
        if code != 0:
            errors.append(f"exit={code} stderr={err.strip()!r} stdout={out.strip()[:200]!r}")
            continue
        verr = verify_response(out, expected, main_sha)
        if verr:
            errors.append(verr)
            continue
        samples.append(elapsed_ms)
    return samples, errors


def run_stream_iters(
    bin_path: Path, repo: Path, env: dict[str, str], warmup: int, iters: int,
    expected: list[dict[str, Any]], main_sha: str,
) -> tuple[list[float], list[str]]:
    samples: list[float] = []
    errors: list[str] = []
    proc = subprocess.Popen(
        [str(bin_path), "request", "--stream"], cwd=str(repo), env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, encoding="utf-8", errors="replace",
    )
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
    try:
        warm_n = max(1, warmup)
        for i in range(warm_n + iters):
            t0 = time.perf_counter()
            proc.stdin.write(QUEUE_REQ_LINE)
            proc.stdin.flush()
            line = proc.stdout.readline()
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            if not line:
                errors.append(f"stream EOF at step {i}")
                break
            verr = verify_response(line, expected, main_sha)
            if verr:
                errors.append(verr)
                continue
            if i >= warm_n:
                samples.append(elapsed_ms)
    finally:
        try:
            proc.stdin.close()
        except OSError:
            pass
        stderr_out = proc.stderr.read()
        rc = proc.wait(timeout=30)
        if rc != 0:
            errors.append(f"stream exited rc={rc} stderr={stderr_out.strip()!r}")
    return samples, errors


def parse_trace2_file(path: Path) -> dict[str, Any]:
    sids: set[str] = set()
    mt_sids: set[str] = set()
    cmds: dict[str, int] = {}
    mt_ops = 0
    if path.exists():
        for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
            if not raw.strip():
                continue
            ev = json.loads(raw)
            kind, sid = ev.get("event"), ev.get("sid", "")
            if kind == "start" and sid:
                sids.add(sid)
            elif kind == "cmd_name":
                name = ev.get("name") or "unknown"
                cmds[name] = cmds.get(name, 0) + 1
                if name == "merge-tree" and sid:
                    mt_sids.add(sid)
            elif kind == "region_enter" and ev.get("label") == "incore_nonrecursive" and sid in mt_sids:
                mt_ops += 1
    return {
        "git_processes": len(sids),
        "merge_tree_processes": len(mt_sids),
        "merge_tree_ops": mt_ops,
        "git_commands": dict(sorted(cmds.items())),
    }


def diff_trace2(two: dict[str, Any], one: dict[str, Any]) -> dict[str, Any]:
    cmds = {
        k: delta for k in sorted(set(two["git_commands"]) | set(one["git_commands"]))
        if (delta := two["git_commands"].get(k, 0) - one["git_commands"].get(k, 0)) != 0
    }
    return {
        "git_processes": two["git_processes"] - one["git_processes"],
        "merge_tree_processes": two["merge_tree_processes"] - one["merge_tree_processes"],
        "merge_tree_ops": two["merge_tree_ops"] - one["merge_tree_ops"],
        "git_commands": cmds,
    }


def measure_trace2(
    bin_path: Path, repo: Path, env: dict[str, str], workload: str,
    trace_dir: Path, tag: str, expected: list[dict[str, Any]], main_sha: str,
) -> tuple[dict[str, Any] | None, str | None]:
    if workload in ("queue_ls", "request_queue"):
        tf = trace_dir / f"{tag}.jsonl"
        cmd = [str(bin_path), "queue", "ls", "--json"] if workload == "queue_ls" else [str(bin_path), "request"]
        stdin = None if workload == "queue_ls" else QUEUE_REQ_LINE
        code, out, err, _ = run_cmd(cmd, repo, dict(env, GIT_TRACE2_EVENT=str(tf)), stdin)
        if code != 0:
            return None, f"trace2 run failed rc={code}: {err.strip()}"
        verr = verify_response(out, expected, main_sha)
        return (None, f"trace2 response invalid: {verr}") if verr else (parse_trace2_file(tf), None)

    # For stream_queue, trace 1 request and 2 requests cleanly and take the exact warm-request delta.
    parsed: list[dict[str, Any]] = []
    for n_reqs in (1, 2):
        tf = trace_dir / f"{tag}-n{n_reqs}.jsonl"
        code, out, err, _ = run_cmd(
            [str(bin_path), "request", "--stream"], repo,
            dict(env, GIT_TRACE2_EVENT=str(tf)), QUEUE_REQ_LINE * n_reqs,
        )
        if code != 0:
            return None, f"trace2 stream(n={n_reqs}) failed rc={code}: {err.strip()}"
        lines = [ln for ln in out.splitlines() if ln.strip()]
        if len(lines) != n_reqs:
            return None, f"trace2 stream(n={n_reqs}) expected {n_reqs} lines, got {len(lines)}"
        for ln in lines:
            verr = verify_response(ln, expected, main_sha)
            if verr:
                return None, f"trace2 stream(n={n_reqs}) invalid: {verr}"
        parsed.append(parse_trace2_file(tf))
    return diff_trace2(parsed[1], parsed[0]), None


def percentile(sorted_xs: list[float], p: float) -> float:
    if len(sorted_xs) == 1:
        return sorted_xs[0]
    pos = (len(sorted_xs) - 1) * (p / 100.0)
    lo, hi = math.floor(pos), math.ceil(pos)
    return sorted_xs[lo] if lo == hi else sorted_xs[lo] + (sorted_xs[hi] - sorted_xs[lo]) * (pos - lo)


def summarize(samples: list[float], failed_count: int, trace2: dict[str, Any] | None) -> dict[str, Any]:
    if not samples:
        return {"sample_count": 0, "failed_samples": failed_count, "median_ms": None,
                "p95_ms": None, "min_ms": None, "max_ms": None, "samples_ms": [], "trace2": trace2}
    xs = sorted(samples)
    return {
        "sample_count": len(xs), "failed_samples": failed_count,
        "median_ms": round(statistics.median(xs), 3), "p95_ms": round(percentile(xs, 95.0), 3),
        "min_ms": round(xs[0], 3), "max_ms": round(xs[-1], 3),
        "samples_ms": [round(x, 3) for x in samples], "trace2": trace2,
    }


def compare_metrics(base: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any] | None:
    if base["median_ms"] is None or cand["median_ms"] is None:
        return None
    pct = lambda b, c: None if b == 0 else round(((c - b) / b) * 100.0, 2)
    out: dict[str, Any] = {
        "median_delta_ms": round(cand["median_ms"] - base["median_ms"], 3),
        "median_delta_pct": pct(base["median_ms"], cand["median_ms"]),
        "p95_delta_ms": round(cand["p95_ms"] - base["p95_ms"], 3),
        "p95_delta_pct": pct(base["p95_ms"], cand["p95_ms"]),
    }
    bt, ct = base.get("trace2"), cand.get("trace2")
    if bt and ct:
        for k in ("git_processes", "merge_tree_processes", "merge_tree_ops"):
            out[f"{k}_delta"] = ct[k] - bt[k]
    return out


def run_case(
    tpl: TemplateState, mode: str, workload: str, binaries: list[tuple[str, Path]],
    repos: dict[str, Path], base_env: dict[str, str], trace_dir: Path,
    args: argparse.Namespace, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    env = workload_env(base_env, mode, workload)
    samples = {label: [] for label, _ in binaries}
    failed_counts = {label: 0 for label, _ in binaries}

    def fail(phase: str, label: str, msg: str, rnd: int | None = None) -> None:
        item: dict[str, Any] = {"phase": phase, "binary": label, "count": tpl.count,
                                "mode": mode, "workload": workload, "message": msg}
        if rnd is not None:
            item["round"] = rnd
        failures.append(item)

    if workload != "stream_queue" and args.warmup > 0:
        for label, bpath in binaries:
            _, errs = run_single_shot_iters(
                bpath, repos[label], env, workload, args.warmup, tpl.expected_snapshot, tpl.main_sha
            )
            for msg in errs:
                fail("warmup", label, msg)

    for r in range(args.rounds):
        order = list(reversed(binaries)) if (len(binaries) == 2 and args.order == "alternate" and r % 2 == 1) else binaries
        for label, bpath in order:
            if workload == "stream_queue":
                s, errs = run_stream_iters(
                    bpath, repos[label], env, args.warmup, args.iters, tpl.expected_snapshot, tpl.main_sha
                )
            else:
                s, errs = run_single_shot_iters(
                    bpath, repos[label], env, workload, args.iters, tpl.expected_snapshot, tpl.main_sha
                )
            samples[label].extend(s)
            failed_counts[label] += len(errs)
            for msg in errs:
                fail("measure", label, msg, r)

    traces: dict[str, dict[str, Any] | None] = {}
    for label, bpath in binaries:
        if rerr := verify_repo_state(repos[label], base_env, tpl.main_sha, tpl.aigit_refs):
            fail("post_measure_check", label, rerr)
        tr, terr = measure_trace2(
            bpath, repos[label], env, workload, trace_dir,
            f"c{tpl.count}-{mode}-{workload}-{label}", tpl.expected_snapshot, tpl.main_sha,
        )
        traces[label] = tr
        if terr:
            fail("trace2", label, terr)
        if rerr2 := verify_repo_state(repos[label], base_env, tpl.main_sha, tpl.aigit_refs):
            fail("post_trace2_check", label, rerr2)

    case: dict[str, Any] = {"count": tpl.count, "mode": mode, "workload": workload, "timing_scope": "end_to_end"}
    for label, _ in binaries:
        case[label] = summarize(samples[label], failed_counts[label], traces[label])
    if len(binaries) == 2:
        case["comparison"] = compare_metrics(case["baseline"], case["candidate"])
    return case


def collect_env_info(cwd: Path, env: dict[str, str]) -> dict[str, Any]:
    loadavg = list(os.getloadavg()) if hasattr(os, "getloadavg") else None
    return {
        "platform": platform.platform(),
        "python": platform.python_version(),
        "git_version": must_run(["git", "--version"], cwd, env).strip(),
        "cpu_count": os.cpu_count(),
        "loadavg": [round(x, 3) for x in loadavg] if loadavg else None,
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }


def emit_json(report: dict[str, Any], out_path: str | None, compact: bool) -> None:
    text = json.dumps(report, ensure_ascii=False, indent=None if compact else 2) + "\n"
    if out_path:
        Path(out_path).write_text(text, encoding="utf-8")
    sys.stdout.write(text)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        counts = parse_counts(args.counts)
        modes = parse_csv_choices(args.modes, ALL_MODES, "--modes")
        workloads = parse_csv_choices(args.workloads, ALL_WORKLOADS, "--workloads")
        if args.warmup < 0 or args.rounds < 1 or args.iters < 1:
            raise ValueError("--warmup must be >= 0, --rounds and --iters must be >= 1")
        binaries: list[tuple[str, Path]] = [("baseline", validate_binary(args.baseline, "baseline"))]
        if args.candidate is not None:
            binaries.append(("candidate", validate_binary(args.candidate, "candidate")))
    except ValueError as exc:
        emit_json({"ok": False, "schema_version": 1, "error": str(exc),
                   "failures": [{"phase": "args", "message": str(exc)}]}, args.out, args.compact)
        return 2

    failures: list[dict[str, Any]] = []
    cases: list[dict[str, Any]] = []
    bin_info: dict[str, Any] = {}
    env_info: dict[str, Any] = {}

    with tempfile.TemporaryDirectory(prefix="aigit-queue-bench-") as tmp_str:
        root = Path(tmp_str)
        home, tmp_dir, trace_dir = root / "home", root / "tmp", root / "traces"
        (home / ".config").mkdir(parents=True)
        tmp_dir.mkdir()
        trace_dir.mkdir()
        gitconfig = home / ".gitconfig"
        gitconfig.write_text("", encoding="utf-8")
        base_env = make_env(home, gitconfig, tmp_dir)

        try:
            env_info = collect_env_info(root, base_env)
            for label, bpath in binaries:
                bin_info[label] = {"path": str(bpath), "version": must_run([str(bpath), "--version"], root, base_env).strip()}
            for count in counts:
                tpl = setup_template_repo(root, base_env, binaries[0][1], count)
                for mode in modes:
                    repos = {}
                    for label, _ in binaries:
                        dst = root / f"work-{count}-{mode}-{label}"
                        shutil.copytree(tpl.repo_dir, dst)
                        repos[label] = dst
                    for workload in workloads:
                        cases.append(run_case(tpl, mode, workload, binaries, repos, base_env, trace_dir, args, failures))
        except Exception as exc:
            failures.append({"phase": "fatal", "message": str(exc)})

    report = {
        "ok": len(failures) == 0,
        "schema_version": 1,
        "timing_scope": "end_to_end",
        "measurement_notes": MEASUREMENT_NOTES,
        "environment": env_info,
        "config": {"counts": counts, "modes": modes, "workloads": workloads,
                   "warmup": args.warmup, "rounds": args.rounds, "iters": args.iters, "order": args.order},
        "binaries": bin_info,
        "cases": cases,
        "failures": failures,
    }
    emit_json(report, args.out, args.compact)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
