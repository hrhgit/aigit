#!/usr/bin/env python3
"""Queue write-lock (strace) and untraced landing throughput benchmark for aigit.

Reuses bench/queue.py template setup, isolation, and percentile helpers without
modifying it. Traces real OS queue.lock holds via `strace -ff -ttt -T -yy`
(multi-lock per-acquire/total/max, trylock EAGAIN, dup/fork/thread inheritance,
CLOEXEC/execve, close/exit, raw-log audit), and separately runs untraced
continuous landing throughput verified against real git commits.
"""
from __future__ import annotations

import argparse, importlib.util, json, os, re, shutil, statistics, subprocess, sys, tempfile, time
from collections import namedtuple
from pathlib import Path
from typing import Any


def _load_queue_bench() -> Any:
    prev = sys.dont_write_bytecode
    sys.dont_write_bytecode = True
    try:
        path = Path(__file__).resolve().with_name("queue.py")
        spec = importlib.util.spec_from_file_location("aigit_bench_queue", path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"unable to load {path}")
        mod = importlib.util.module_from_spec(spec)
        sys.modules["aigit_bench_queue"] = mod
        spec.loader.exec_module(mod)
        return mod
    finally:
        sys.dont_write_bytecode = prev


qbench = _load_queue_bench()
ALL_SECTIONS = ("lock", "throughput")
ALL_LOCK_WORKLOADS = ("queue_ls", "request_queue", "request_verdict", "request_enqueue")
ALL_TP_WORKLOADS = ("enqueue_land", "stream_land")
TRACE_SYSCALLS = (
    "?open,openat,?openat2,?creat,flock,fcntl,?fcntl64,ioctl,close,?close_range,"
    "dup,?dup2,dup3,clone,?clone3,?fork,?vfork,execve,?execveat,exit,exit_group,?unshare"
)
MEASUREMENT_NOTES = [
    "queue.lock holds come strictly from strace -ff -ttt -T -yy OS lock events (flock return to final release), never command wall time.",
    "strace ptrace overhead inflates traced ms (reported via untraced_wall_ms and strace_overhead.wall_ratio); use traced holds for same-trace comparisons, not untraced latency.",
    "Continuous landing throughput runs completely untraced (no strace, no GIT_TRACE2_EVENT) with every commit, parent, trailer, and blob verified via git.",
    "Runs only in isolated temporary dirs and HOME; never accesses real repos, network, or accounts.",
]
LINE_RE = re.compile(r"^(\d+\.\d+)\s+(.*)$")
EXIT_RE = re.compile(r"^\+\+\+ (?:exited with \d+|killed by \S+(?: \(core dumped\))?) \+\+\+$")
RESUMED_RE = re.compile(r"^<\.\.\. ([A-Za-z0-9_]+) resumed>(.*)$")
TAIL_RE = re.compile(r"^=\s*(.+?)(?:\s+<(\d+\.\d+)>)?$")
INT_RE = re.compile(r"^(-?\d+)")

TraceEvent = namedtuple("TraceEvent", "pid seq entry_ts eff_ts name args_str args ret_val ret_str dur")
LockTraceResult = namedtuple(
    "LockTraceResult",
    "holds_ms total_hold_ms max_hold_ms lock_count trylock_failures acquire_wait_total_ms release_reasons audit errors",
)


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Benchmark aigit queue.lock hold time and landing throughput.")
    ap.add_argument("baseline", help="Absolute path to baseline aigit binary.")
    ap.add_argument("candidate", nargs="?", default=None, help="Optional comparison aigit binary.")
    for flag, default in (("--sections", "lock,throughput"), ("--counts", "0,1,32"), ("--modes", "lib,no_lib"),
                          ("--lock-workloads", ",".join(ALL_LOCK_WORKLOADS)), ("--tp-workloads", ",".join(ALL_TP_WORKLOADS))):
        ap.add_argument(flag, default=default)
    for flag, default in (("--warmup", 1), ("--rounds", 5), ("--iters", 5), ("--overhead-iters", 3),
                          ("--tp-warmup", 2), ("--tp-rounds", 5), ("--tp-landings", 20)):
        ap.add_argument(flag, type=int, default=default)
    ap.add_argument("--order", choices=("alternate", "fixed"), default="alternate")
    ap.add_argument("--seccomp", choices=("auto", "on", "off"), default="auto")
    ap.add_argument("--out", default=None)
    ap.add_argument("--compact", action="store_true")
    return ap.parse_args(argv)


def _strace_cmd(out_prefix: Path, use_sc: bool, cmd: list[str]) -> list[str]:
    base = ["strace", "-ff", "-ttt", "-T", "-yy"] + (["--seccomp-bpf"] if use_sc else [])
    return [*base, "-e", f"trace={TRACE_SYSCALLS}", "-o", str(out_prefix), *cmd]


def detect_strace(root: Path, env: dict[str, str], seccomp_opt: str) -> tuple[str, bool]:
    if sys.platform != "linux":
        raise RuntimeError(f"strace lock benchmark requires Linux (got {sys.platform}); use --sections throughput")
    if shutil.which("strace", path=env.get("PATH")) is None:
        raise RuntimeError("strace not found in PATH; install strace or use --sections throughput")
    ver = qbench.must_run(["strace", "--version"], root, env).splitlines()[0].strip()

    def probe(sc: bool) -> tuple[bool, str]:
        pdir = root / f"strace-probe-{'sc' if sc else 'plain'}"
        pdir.mkdir(exist_ok=True)
        rc, _, err, _ = qbench.run_cmd(_strace_cmd(pdir / "p", sc, [sys.executable, "-c", ""]), root, env)
        return (rc == 0 and any(pdir.glob("p.*"))), err.strip()

    if seccomp_opt in ("on", "auto"):
        ok, err = probe(True)
        if ok:
            return ver, True
        if seccomp_opt == "on":
            raise RuntimeError(f"strace --seccomp-bpf preflight failed: {err}")
    ok, err = probe(False)
    if not ok:
        raise RuntimeError(f"strace preflight failed (check ptrace permissions): {err}")
    return ver, False


def _parse_call(text: str) -> tuple[str, str, list[str], str] | None:
    lp = text.find("(")
    if lp <= 0:
        return None
    args, cur = [], []
    depths = {"(": 0, "[": 0, "{": 0, "<": 0}
    closers = {")": "(", "]": "[", "}": "{", ">": "<"}
    in_str = esc = False
    for idx in range(lp + 1, len(text)):
        ch = text[idx]
        if in_str:
            cur.append(ch)
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch == ")" and not any(depths.values()):
            if tail := "".join(cur).strip():
                args.append(tail)
            return text[:lp].strip(), text[lp + 1 : idx], args, text[idx + 1 :].strip()
        elif ch == "," and not any(depths.values()):
            args.append("".join(cur).strip())
            cur = []
            continue
        elif ch in depths:
            depths[ch] += 1
        elif ch in closers and depths[closers[ch]] > 0:
            depths[closers[ch]] -= 1
        cur.append(ch)
    return None


def parse_fd_token(token: str) -> tuple[int | None, str | None]:
    s = token.strip()
    if not (m := INT_RE.match(s)):
        return None, None
    fd, pos = int(m.group(1)), m.end()
    if pos < len(s) and s[pos] == "<":
        depth = 0
        for idx in range(pos, len(s)):
            depth += (s[idx] == "<") - (s[idx] == ">")
            if depth == 0:
                return fd, s[pos + 1 : idx]
    return fd, None


def _match_target(path: str | None, t_real: str, t_raw: str) -> bool:
    if not path:
        return False
    cleaned = path[:-10] if path.endswith(" (deleted)") else path
    if cleaned in (t_real, t_raw):
        return True
    return os.path.isabs(cleaned) and "queue.lock" in cleaned and os.path.realpath(cleaned) == t_real


def _parse_pid_file(path: Path, pid: int) -> list[TraceEvent]:
    events: list[TraceEvent] = []
    pending: tuple[float, str] | None = None
    saw_exit, last_exit = False, None
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if not (lm := LINE_RE.match(raw)):
            continue
        ts, rest = float(lm.group(1)), lm.group(2)
        if EXIT_RE.match(rest):
            saw_exit, pending = True, None
            events.append(TraceEvent(pid, len(events), ts, ts, "proc_exit", "", [], None, "", 0.0))
            continue
        if rest.startswith("--- "):
            continue
        if rest.endswith(" <unfinished ...>"):
            pending = (ts, rest[:-17])
            continue
        if rm := RESUMED_RE.match(rest):
            if pending is None:
                continue
            entry_ts, rest, pending, resumed = pending[0], pending[1] + rm.group(2), None, True
        else:
            entry_ts, resumed = ts, False
        if (parsed := _parse_call(rest)) is None or (tm := TAIL_RE.match(parsed[3])) is None:
            continue
        name, args_str, args, _ = parsed
        ret_str, dur_str = tm.group(1).strip(), tm.group(2)
        dur = float(dur_str) if dur_str else (max(0.0, ts - entry_ts) if resumed else 0.0)
        ret_val = int(rm2.group(1)) if (rm2 := INT_RE.match(ret_str)) else None
        eff_ts = entry_ts if name in ("clone", "clone3", "fork", "vfork") else entry_ts + dur
        if name in ("exit", "exit_group"):
            last_exit = eff_ts
        events.append(TraceEvent(pid, len(events), entry_ts, eff_ts, name, args_str, args, ret_val, ret_str, dur))
    if not saw_exit and last_exit is not None:
        events.append(TraceEvent(pid, len(events), last_exit, last_exit, "proc_exit", "", [], None, "", 0.0))
    for i in range(len(events) - 1):
        if events[i].eff_ts > events[i + 1].entry_ts:
            events[i] = events[i]._replace(eff_ts=events[i + 1].entry_ts)
    return events


class _LockTracker:
    def __init__(self, t_real: str, t_raw: str) -> None:
        self.t_real, self.t_raw = t_real, t_raw
        self.tables: dict[int, tuple[dict[int, list[Any]], set[int]]] = {}
        self.ofds: list[list[Any]] = []  # [id, refs, locked, mode, start, wait_ms]
        self.holds_ms: list[float] = []
        self.waits_ms: list[float] = []
        self.reasons: dict[str, int] = {}
        self.errors: list[str] = []
        self.acquires = self.relocks = self.trylock_eagain = self.lock_errs = self.fallbacks = 0

    def _finish(self, ofd: list[Any], ts: float, reason: str) -> None:
        if not ofd[2]:
            return
        dur_ms = (ts - ofd[4]) * 1000.0
        if dur_ms < -0.05:
            self.errors.append(f"negative lock hold {dur_ms:.3f}ms on ofd {ofd[0]}")
        self.holds_ms.append(max(0.0, dur_ms))
        self.waits_ms.append(ofd[5])
        self.reasons[reason] = self.reasons.get(reason, 0) + 1
        ofd[2], ofd[3] = False, None

    def _close_fd(self, fds: dict[int, list[Any]], fd: int, ts: float, reason: str) -> None:
        if (ent := fds.pop(fd, None)) is None:
            return
        ent[0][1] -= 1
        if ent[0][1] <= 0:
            ent[0][1] = 0
            self._finish(ent[0], ts, reason)

    def _clone_fds(self, src: dict[int, list[Any]], owner: int) -> tuple[dict[int, list[Any]], set[int]]:
        dst = {fd: [ofd, clo] for fd, (ofd, clo) in src.items()}
        for ofd, _ in dst.values():
            ofd[1] += 1
        return dst, {owner}

    def _get_ent(self, fds: dict[int, list[Any]], fd: int | None, path: str | None) -> list[Any] | None:
        if fd is None:
            return None
        if (ent := fds.get(fd)) is None and _match_target(path, self.t_real, self.t_raw):
            ofd = [len(self.ofds) + 1, 1, False, None, 0.0, 0.0]
            self.ofds.append(ofd)
            ent = fds[fd] = [ofd, False]
            self.fallbacks += 1
        return ent

    def _dup_fd(self, fds: dict[int, list[Any]], old_tok: str, new_fd: int, clo: bool, ts: float) -> None:
        old_ent = self._get_ent(fds, *parse_fd_token(old_tok))
        self._close_fd(fds, new_fd, ts, "dup_overwrite")
        if old_ent is not None:
            old_ent[0][1] += 1
            fds[new_fd] = [old_ent[0], clo]

    def _handle_flock(self, ev: TraceEvent, fds: dict[int, list[Any]]) -> None:
        if len(ev.args) < 2 or (ent := self._get_ent(fds, *parse_fd_token(ev.args[0]))) is None:
            return
        op, ofd = ev.args[1], ent[0]
        if ev.ret_val is None or ev.ret_val < 0:
            if ev.ret_val is not None:
                if "LOCK_NB" in op and ("EAGAIN" in ev.ret_str or "EWOULDBLOCK" in ev.ret_str):
                    self.trylock_eagain += 1
                else:
                    self.lock_errs += 1
            return
        if "LOCK_UN" in op:
            self._finish(ofd, ev.eff_ts, "unlock")
        elif "LOCK_EX" in op or "LOCK_SH" in op:
            mode = "LOCK_EX" if "LOCK_EX" in op else "LOCK_SH"
            if ofd[2] and ofd[3] == mode:
                self.relocks += 1
            else:
                if ofd[2]:
                    self._finish(ofd, ev.eff_ts, "mode_change")
                ofd[2], ofd[3], ofd[4], ofd[5] = True, mode, ev.eff_ts, ev.dur * 1000.0
                self.acquires += 1

    def _handle_fd_op(self, ev: TraceEvent, fds: dict[int, list[Any]], owners: set[int]) -> None:
        nm, args, ret, ts = ev.name, ev.args, ev.ret_val, ev.eff_ts
        if nm in ("open", "openat", "openat2", "creat") and ret is not None and ret >= 0:
            rpath = parse_fd_token(ev.ret_str)[1]
            pidx = 0 if nm in ("open", "creat") else 1
            if rpath is None and pidx < len(args) and len(args[pidx]) >= 2 and args[pidx][0] == '"':
                rpath = args[pidx][1:-1]
            if _match_target(rpath, self.t_real, self.t_raw):
                self._close_fd(fds, ret, ts, "open_reuse")
                ofd = [len(self.ofds) + 1, 1, False, None, 0.0, 0.0]
                self.ofds.append(ofd)
                fidx = 1 if nm == "open" else 2
                fds[ret] = [ofd, nm != "creat" and fidx < len(args) and "O_CLOEXEC" in args[fidx]]
        elif nm in ("dup", "dup2", "dup3") and ret is not None and ret >= 0 and args:
            if not (nm == "dup2" and parse_fd_token(args[0])[0] == ret):
                self._dup_fd(fds, args[0], ret, nm == "dup3" and len(args) > 2 and "O_CLOEXEC" in args[2], ts)
        elif nm in ("fcntl", "fcntl64") and len(args) >= 2:
            fd, fd_path = parse_fd_token(args[0])
            cmd = args[1].strip()
            if cmd in ("F_DUPFD", "F_DUPFD_CLOEXEC") and ret is not None and ret >= 0:
                self._dup_fd(fds, args[0], ret, cmd == "F_DUPFD_CLOEXEC", ts)
            elif cmd == "F_SETFD" and ret == 0 and fd in fds:
                arg2 = args[2].strip() if len(args) > 2 else ""
                fds[fd][1] = ("FD_CLOEXEC" in arg2) or (arg2 == "1")
            elif cmd in ("F_SETLK", "F_SETLKW", "F_OFD_SETLK", "F_OFD_SETLKW") and (
                (fd in fds) or _match_target(fd_path, self.t_real, self.t_raw)
            ):
                self.errors.append(f"unexpected fcntl lock {cmd} on queue.lock")
        elif nm == "ioctl" and ret == 0 and len(args) >= 2:
            fd = parse_fd_token(args[0])[0]
            if fd in fds and args[1].strip() in ("FIOCLEX", "FIONCLEX"):
                fds[fd][1] = args[1].strip() == "FIOCLEX"
        elif nm == "close" and args and (ret == 0 or "EINTR" in ev.ret_str):
            if (fd := parse_fd_token(args[0])[0]) is not None:
                self._close_fd(fds, fd, ts, "close")
        elif nm == "close_range" and ret == 0 and len(args) >= 2:
            lo_fd = parse_fd_token(args[0])[0]
            hi_tok = args[1].strip()
            hi_fd = 0xFFFFFFFF if "~0" in hi_tok else (int(hi_tok, 0) if hi_tok.startswith("0x") else parse_fd_token(hi_tok)[0])
            if lo_fd is None or hi_fd is None:
                return
            flags = args[2] if len(args) > 2 else ""
            if "CLOSE_RANGE_UNSHARE" in flags and len(owners) > 1:
                owners.discard(ev.pid)
                self.tables[ev.pid] = self._clone_fds(fds, ev.pid)
                fds = self.tables[ev.pid][0]
            for fd in [f for f in list(fds) if lo_fd <= f <= hi_fd]:
                if "CLOSE_RANGE_CLOEXEC" in flags:
                    fds[fd][1] = True
                else:
                    self._close_fd(fds, fd, ts, "close")
        elif nm == "unshare" and ret == 0 and args and "CLONE_FILES" in args[0] and len(owners) > 1:
            owners.discard(ev.pid)
            self.tables[ev.pid] = self._clone_fds(fds, ev.pid)

    def replay(self, events: list[TraceEvent]) -> None:
        for ev in events:
            fds, owners = self.tables.setdefault(ev.pid, ({}, {ev.pid}))
            nm, ret, ts = ev.name, ev.ret_val, ev.eff_ts
            if nm == "flock":
                self._handle_flock(ev, fds)
            elif nm in ("clone", "clone3", "fork", "vfork") and ret is not None and ret > 0:
                if nm in ("clone", "clone3") and "CLONE_FILES" in ev.args_str:
                    owners.add(ret)
                    self.tables[ret] = (fds, owners)
                else:
                    self.tables[ret] = self._clone_fds(fds, ret)
            elif nm in ("execve", "execveat") and ret == 0:
                for fd in [f for f, ent in list(fds.items()) if ent[1]]:
                    self._close_fd(fds, fd, ts, "execve_cloexec")
            elif nm == "proc_exit":
                owners.discard(ev.pid)
                if not owners:
                    for fd in list(fds):
                        self._close_fd(fds, fd, ts, "exit")
            else:
                self._handle_fd_op(ev, fds, owners)


def parse_strace_dir(trace_dir: Path, prefix: str, target_lock: Path) -> LockTraceResult:
    t_raw, t_real = str(target_lock), os.path.realpath(str(target_lock))
    files = [fp for fp in sorted(trace_dir.glob(f"{prefix}.*")) if fp.name[len(prefix) + 1 :].isdigit()]
    if not files:
        return LockTraceResult([], 0.0, 0.0, 0, 0, 0.0, {}, {"trace_files_parsed": 0}, ["no strace output files found"])
    events, parent_of, traced_pids = [], {}, set()
    raw_ok = raw_eagain = 0
    for fp in files:
        pid = int(fp.name[len(prefix) + 1 :])
        traced_pids.add(pid)
        for ev in _parse_pid_file(fp, pid):
            if ev.name in ("clone", "clone3", "fork", "vfork") and ev.ret_val and ev.ret_val > 0:
                parent_of[ev.ret_val] = pid
            elif ev.name == "flock" and len(ev.args) >= 2 and _match_target(parse_fd_token(ev.args[0])[1], t_real, t_raw):
                op = ev.args[1]
                if ev.ret_val == 0 and "LOCK_UN" not in op and ("LOCK_EX" in op or "LOCK_SH" in op):
                    raw_ok += 1
                elif ev.ret_val == -1 and "LOCK_NB" in op and ("EAGAIN" in ev.ret_str or "EWOULDBLOCK" in ev.ret_str):
                    raw_eagain += 1
            events.append(ev)
    depths = {}
    for p in traced_pids:
        cur, d, seen = p, 0, set()
        while cur in parent_of and cur not in seen:
            seen.add(cur)
            cur, d = parent_of[cur], d + 1
        depths[p] = d
    events.sort(key=lambda e: (e.eff_ts, depths.get(e.pid, 0), e.pid, e.seq))
    tr = _LockTracker(t_real, t_raw)
    tr.replay(events)
    unreleased = sum(1 for ofd in tr.ofds if ofd[2])
    if unreleased:
        tr.errors.append(f"{unreleased} queue.lock acquisition(s) were never released before trace end")
    if raw_ok != tr.acquires + tr.relocks:
        tr.errors.append(f"raw flock audit mismatch: raw={raw_ok} parsed={tr.acquires}+{tr.relocks}")
    if raw_eagain != tr.trylock_eagain:
        tr.errors.append(f"raw trylock EAGAIN mismatch: raw={raw_eagain} parsed={tr.trylock_eagain}")
    audit = {
        "trace_files_parsed": len(traced_pids), "raw_success_flocks": raw_ok,
        "parsed_acquires": tr.acquires, "parsed_relocks": tr.relocks,
        "raw_trylock_eagain": raw_eagain, "parsed_trylock_eagain": tr.trylock_eagain,
        "lock_errors": tr.lock_errs, "fallback_fd_binds": tr.fallbacks, "unreleased_locks": unreleased,
    }
    return LockTraceResult(
        tr.holds_ms, sum(tr.holds_ms), max(tr.holds_ms, default=0.0), len(tr.holds_ms),
        tr.trylock_eagain, sum(tr.waits_ms), tr.reasons, audit, tr.errors,
    )


def dist_stats(samples: list[float], sfx: str = "_ms") -> dict[str, Any]:
    if not samples:
        return {"sample_count": 0, f"p50{sfx}": None, f"p95{sfx}": None, f"min{sfx}": None, f"max{sfx}": None}
    xs = sorted(samples)
    return {
        "sample_count": len(xs), f"p50{sfx}": round(statistics.median(xs), 3),
        f"p95{sfx}": round(qbench.percentile(xs, 95.0), 3), f"min{sfx}": round(xs[0], 3), f"max{sfx}": round(xs[-1], 3),
    }


def _pct(base: float | None, cand: float | None) -> float | None:
    return None if (base is None or cand is None or base == 0) else round(((cand - base) / base) * 100.0, 2)


def _make_commit(repo: Path, env: dict[str, str], idx: Path, base_sha: str, cid: str, fname: str, body: str) -> str:
    idx_env = dict(env, GIT_INDEX_FILE=str(idx))
    qbench.must_run(["git", "read-tree", base_sha], repo, idx_env)
    blob = qbench.must_run(["git", "hash-object", "-w", "--stdin"], repo, env, body).strip()
    qbench.must_run(["git", "update-index", "--add", "--cacheinfo", f"100644,{blob},{fname}"], repo, idx_env)
    tree = qbench.must_run(["git", "write-tree"], repo, idx_env).strip()
    return qbench.must_run(["git", "commit-tree", tree, "-p", base_sha], repo, env, f"bench {fname}\n\nAigit-Change: {cid}\n").strip()


def _run_one_lock_op(
    bin_path: Path, repo: Path, base_env: dict[str, str], mode: str, workload: str,
    tpl: Any, seq: int, traced: bool, trace_dir: Path | None, use_sc: bool,
) -> tuple[float, LockTraceResult | None, str | None]:
    env = dict(base_env, **({"AIGIT_NO_LIB": "1"} if mode == "no_lib" else {}),
               **({"AIGIT_NO_RUNNER": "1"} if workload != "queue_ls" else {}))
    cleanup_cid, v_target = None, (tpl.expected_snapshot[0]["candidate"] if tpl.count > 0 else tpl.main_sha)
    if workload == "queue_ls":
        cmd, stdin = [str(bin_path), "queue", "ls", "--json"], None
    elif workload == "request_queue":
        cmd, stdin = [str(bin_path), "request"], qbench.QUEUE_REQ_LINE
    elif workload == "request_verdict":
        req = {"protocol": qbench.PROTOCOL, "op": "verdict", "by": qbench.PRE_LAND_CHECK, "commit": v_target, "decision": "pending"}
        cmd, stdin = [str(bin_path), "request"], json.dumps(req, separators=(",", ":")) + "\n"
    else:
        cleanup_cid, idx = f"e{seq:031x}", repo.parent / f"enq-idx-{seq}"
        ver = _make_commit(repo, base_env, idx, tpl.base_sha, cleanup_cid, f"enq_{seq:06d}.txt", f"enqueue-{seq}\n")
        idx.unlink(missing_ok=True)
        qbench.run_request(bin_path, repo, base_env, {"op": "publish", "change": cleanup_cid, "commit": ver})
        cmd = [str(bin_path), "request"]
        stdin = json.dumps({"protocol": qbench.PROTOCOL, "op": "enqueue", "change": cleanup_cid, "version": ver}, separators=(",", ":")) + "\n"

    tdir = (trace_dir / f"s{seq}") if (traced and trace_dir is not None) else None
    if tdir is not None:
        tdir.mkdir(parents=True, exist_ok=True)
    rc, out, err, wall_ms = qbench.run_cmd(_strace_cmd(tdir / "t", use_sc, cmd) if tdir else cmd, repo, env, stdin)
    op_err, enq_entry = None, None
    if rc != 0:
        op_err = f"exit={rc} stderr={err.strip()[:200]!r}"
    elif workload in ("queue_ls", "request_queue"):
        op_err = qbench.verify_response(out, tpl.expected_snapshot, tpl.main_sha)
    else:
        try:
            d = json.loads(out)
        except Exception as exc:
            op_err = f"invalid json: {exc}"
        else:
            if not d.get("ok", False):
                op_err = f"response ok is not true: {d}"
            elif workload == "request_verdict":
                if (d.get("by"), d.get("commit"), d.get("decision"), d.get("used")) != (qbench.PRE_LAND_CHECK, v_target, "pending", tpl.count > 0):
                    op_err = f"unexpected verdict reply: {d}"
            elif not isinstance((enq_entry := d.get("entry")), int) or d.get("state") != "queued" or not qbench.is_hex40(d.get("candidate")):
                op_err = f"unexpected enqueue reply: {d}"

    tres = None
    if tdir is not None:
        tres = parse_strace_dir(tdir, "t", repo / ".git" / "aigit" / "queue.lock")
        shutil.rmtree(tdir, ignore_errors=True)
        if op_err is None:
            if tres.errors:
                op_err = "; ".join(tres.errors)
            elif tres.trylock_failures > 0:
                op_err = f"unexpected queue.lock contention: {tres.trylock_failures} trylock EAGAIN"
            elif workload in ("request_verdict", "request_enqueue") and tres.lock_count < 1:
                op_err = f"write workload {workload} recorded 0 queue.lock acquisitions"
            elif tres.total_hold_ms > wall_ms + 5.0:
                op_err = f"lock hold {tres.total_hold_ms:.3f}ms exceeded traced wall {wall_ms:.3f}ms"
    if cleanup_cid is not None:
        if enq_entry is not None:
            qbench.run_request(bin_path, repo, base_env, {"op": "cancel", "entry": enq_entry})
        qbench.run_request(bin_path, repo, base_env, {"op": "close", "change": cleanup_cid, "reason": "bench-cleanup"})
    return wall_ms, tres, op_err


def _verify_lock_repo(repo: Path, base_env: dict[str, str], bin_path: Path, tpl: Any, workload: str) -> str | None:
    if workload != "request_enqueue":
        return qbench.verify_repo_state(repo, base_env, tpl.main_sha, tpl.aigit_refs)
    try:
        am = qbench.must_run(["git", "rev-parse", "refs/aigit/main"], repo, base_env).strip()
        bm = qbench.must_run(["git", "rev-parse", "refs/heads/main"], repo, base_env).strip()
        st = qbench.must_run(["git", "status", "--porcelain"], repo, base_env).strip()
        qo = qbench.must_run([str(bin_path), "queue", "ls", "--json"], repo, dict(base_env, AIGIT_NO_RUNNER="1"))
    except Exception as exc:
        return f"repo state check failed: {exc}"
    if am != tpl.main_sha or bm != tpl.main_sha or st or (repo / ".git" / "aigit" / "queue.log").exists():
        return f"repo state drifted: aigit={am} branch={bm} expected={tpl.main_sha} status={st!r}"
    return qbench.verify_response(qo, tpl.expected_snapshot, tpl.main_sha)


def _summarize_lock(recs: list[tuple[float, LockTraceResult]], failed: int, untraced: list[float]) -> dict[str, Any]:
    counts = [r.lock_count for _, r in recs]
    reasons: dict[str, int] = {}
    keys = ("trace_files_parsed", "raw_success_flocks", "parsed_acquires", "parsed_relocks",
            "raw_trylock_eagain", "parsed_trylock_eagain", "lock_errors", "fallback_fd_binds", "unreleased_locks")
    audit: dict[str, Any] = {k: sum(r.audit.get(k, 0) for _, r in recs) for k in keys}
    for _, r in recs:
        for k, v in r.release_reasons.items():
            reasons[k] = reasons.get(k, 0) + v
    audit["release_reasons"] = reasons
    tw, uw, lt = dist_stats([w for w, _ in recs]), dist_stats(untraced), dist_stats([r.total_hold_ms for _, r in recs])
    ratio = round(tw["p50_ms"] / uw["p50_ms"], 3) if (tw["p50_ms"] and uw["p50_ms"]) else None
    delta = round(tw["p50_ms"] - uw["p50_ms"], 3) if (tw["p50_ms"] is not None and uw["p50_ms"] is not None) else None
    share = round(lt["p50_ms"] / tw["p50_ms"], 4) if (lt["p50_ms"] is not None and tw["p50_ms"]) else None
    return {
        "sample_count": len(recs), "failed_samples": failed, "lock_acquires_total": sum(counts),
        "lock_count_per_op": {"min": min(counts), "p50": round(statistics.median(counts), 3), "max": max(counts)} if counts else None,
        "trylock_failures_total": sum(r.trylock_failures for _, r in recs),
        "lock_total_hold_ms": lt, "lock_max_hold_ms": dist_stats([r.max_hold_ms for _, r in recs]),
        "lock_per_acquire_ms": dist_stats([h for _, r in recs for h in r.holds_ms]),
        "acquire_wait_total_ms": dist_stats([r.acquire_wait_total_ms for _, r in recs]),
        "traced_wall_ms": tw, "untraced_wall_ms": uw,
        "strace_overhead": {"wall_ratio": ratio, "wall_delta_ms": delta, "lock_total_share_of_traced_wall": share},
        "trace_audit": audit,
    }


def run_lock_case(
    tpl: Any, mode: str, workload: str, binaries: list[tuple[str, Path]], root: Path,
    base_env: dict[str, str], args: argparse.Namespace, use_sc: bool, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    repos = {lbl: root / f"lk-{tpl.count}-{mode}-{workload}-{lbl}" for lbl, _ in binaries}
    for dst in repos.values():
        shutil.copytree(tpl.repo_dir, dst)
    recs: dict[str, list[tuple[float, LockTraceResult]]] = {lbl: [] for lbl, _ in binaries}
    untraced: dict[str, list[float]] = {lbl: [] for lbl, _ in binaries}
    failed, seq, tdir = {lbl: 0 for lbl, _ in binaries}, 0, root / f"tr-{tpl.count}-{mode}-{workload}"
    tdir.mkdir()
    fail = lambda ph, lb, msg, rn=None: failures.append(
        {"section": "lock", "phase": ph, "binary": lb, "count": tpl.count, "mode": mode, "workload": workload,
         "message": msg, **({"round": rn} if rn is not None else {})}
    )
    try:
        for _ in range(args.warmup):
            for lbl, bp in binaries:
                seq += 1
                if err := _run_one_lock_op(bp, repos[lbl], base_env, mode, workload, tpl, seq, False, None, use_sc)[2]:
                    fail("warmup", lbl, err)
        for r in range(args.rounds):
            order = list(reversed(binaries)) if (len(binaries) == 2 and args.order == "alternate" and r % 2 == 1) else binaries
            for lbl, bp in order:
                for _ in range(args.iters):
                    seq += 1
                    w_ms, tres, err = _run_one_lock_op(bp, repos[lbl], base_env, mode, workload, tpl, seq, True, tdir, use_sc)
                    if err or tres is None:
                        failed[lbl] += 1
                        fail("measure", lbl, err or "missing trace result", r)
                    else:
                        recs[lbl].append((w_ms, tres))
        for lbl, bp in binaries:
            for _ in range(args.overhead_iters):
                seq += 1
                w_ms, _, err = _run_one_lock_op(bp, repos[lbl], base_env, mode, workload, tpl, seq, False, None, use_sc)
                fail("overhead_probe", lbl, err) if err else untraced[lbl].append(w_ms)
            if rerr := _verify_lock_repo(repos[lbl], base_env, bp, tpl, workload):
                fail("post_check", lbl, rerr)
    finally:
        shutil.rmtree(tdir, ignore_errors=True)
        for dst in repos.values():
            shutil.rmtree(dst, ignore_errors=True)

    case: dict[str, Any] = {"count": tpl.count, "mode": mode, "workload": workload, "timing_scope": "strace_queue_lock"}
    for lbl, _ in binaries:
        case[lbl] = _summarize_lock(recs[lbl], failed[lbl], untraced[lbl])
    if len(binaries) == 2:
        b, c = case["baseline"], case["candidate"]
        bt, ct, bm, cm = b["lock_total_hold_ms"], c["lock_total_hold_ms"], b["lock_max_hold_ms"], c["lock_max_hold_ms"]
        bu, cu = b["untraced_wall_ms"]["p50_ms"], c["untraced_wall_ms"]["p50_ms"]
        case["comparison"] = None if (bt["p50_ms"] is None or ct["p50_ms"] is None) else {
            "lock_total_hold_p50_delta_ms": round(ct["p50_ms"] - bt["p50_ms"], 3),
            "lock_total_hold_p50_delta_pct": _pct(bt["p50_ms"], ct["p50_ms"]),
            "lock_total_hold_p95_delta_ms": round(ct["p95_ms"] - bt["p95_ms"], 3),
            "lock_total_hold_p95_delta_pct": _pct(bt["p95_ms"], ct["p95_ms"]),
            "lock_max_hold_p50_delta_ms": round(cm["p50_ms"] - bm["p50_ms"], 3),
            "lock_max_hold_p95_delta_ms": round(cm["p95_ms"] - bm["p95_ms"], 3),
            "lock_acquires_total_delta": c["lock_acquires_total"] - b["lock_acquires_total"],
            **({"untraced_wall_p50_delta_ms": round(cu - bu, 3), "untraced_wall_p50_delta_pct": _pct(bu, cu)}
               if bu is not None and cu is not None else {}),
        }
    return case


def setup_tp_template(root: Path, base_env: dict[str, str], baseline_bin: Path, total: int) -> tuple[Path, str, list[tuple[str, str, str, str]]]:
    tp_root = root / "tp-base"
    tp_root.mkdir(parents=True)
    tpl = qbench.setup_template_repo(tp_root, base_env, baseline_bin, 0)
    qbench.must_run(["git", "config", "--unset", "aigit.preLand"], tpl.repo_dir, base_env)
    idx, items = tp_root / "tp-idx", []
    for i in range(total):
        cid, fname, body = f"c{i + 1:031x}", f"land_{i:04d}.txt", f"landed-payload-{i}\n"
        ver = _make_commit(tpl.repo_dir, base_env, idx, tpl.base_sha, cid, fname, body)
        qbench.run_request(baseline_bin, tpl.repo_dir, base_env, {"op": "publish", "change": cid, "commit": ver})
        items.append((cid, ver, fname, body))
    idx.unlink(missing_ok=True)
    return tpl.repo_dir, tpl.main_sha, items


def verify_landed_git_commits(
    repo: Path, env: dict[str, str], start_main: str, expected: list[tuple[str, str, str, str]], landed: list[str],
) -> tuple[int, str | None]:
    try:
        end = qbench.must_run(["git", "rev-parse", "refs/aigit/main"], repo, env).strip()
        commits = [s for s in qbench.must_run(["git", "rev-list", "--reverse", "--first-parent", f"{start_main}..{end}"], repo, env).splitlines() if s]
        if commits != landed:
            return 0, f"git rev-list mismatch: got {len(commits)}, expected {len(landed)}"
        raw = qbench.must_run(["git", "log", "--reverse", "--first-parent", "--format=%H%x00%P%x00%B%x1e", f"{start_main}..{end}"], repo, env)
        recs = [r.strip("\n") for r in raw.split("\x1e") if r.strip("\n")]
        if len(recs) != len(expected):
            return 0, f"git log record count {len(recs)} != {len(expected)}"
        prev = start_main
        for i, (rec, (cid, ver, _, _)) in enumerate(zip(recs, expected)):
            sha, parents, body = rec.split("\x00", 2)
            if sha != landed[i] or parents.split() != [prev]:
                return 0, f"commit {i} chain mismatch: sha={sha} parents={parents!r} expected_parent={prev}"
            if f"Aigit-Change: {cid}" not in body or f"Aigit-Version: {ver}" not in body:
                return 0, f"commit {i} ({sha}) missing Aigit-Change/Aigit-Version trailers"
            prev = sha
        present = {ln.split("\t", 1)[1] for ln in qbench.must_run(["git", "ls-tree", end], repo, env).splitlines()}
        if missing := [fn for _, _, fn, _ in expected if fn not in present]:
            return 0, f"landed files missing from {end}: {missing[:5]}"
        specs = ("\n".join(f"{end}:{fn}" for _, _, fn, _ in expected) + "\n").encode("utf-8")
        proc = subprocess.run(["git", "cat-file", "--batch"], cwd=str(repo), env=env, input=specs, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if proc.returncode != 0:
            return 0, f"git cat-file --batch failed: {proc.stderr.decode('utf-8', 'replace').strip()}"
        buf, pos = proc.stdout, 0
        for _, _, fn, body in expected:
            nl = buf.index(b"\n", pos)
            size = int(buf[pos:nl].decode("utf-8").split()[2])
            if buf[nl + 1 : nl + 1 + size].decode("utf-8") != body:
                return 0, f"blob mismatch for {fn}"
            pos = nl + 1 + size + 1
        if qbench.must_run(["git", "status", "--porcelain"], repo, env).strip() or (repo / ".git" / "aigit" / "queue.log").exists():
            return 0, "working tree dirtied or unexpected queue.log during landing"
        return len(commits), None
    except Exception as exc:
        return 0, f"git verification error: {exc}"


def _run_tp_round(
    bin_path: Path, repo: Path, base_env: dict[str, str], mode: str, workload: str,
    start_main: str, items: list[tuple[str, str, str, str]], warmup: int,
) -> tuple[float, list[float], int, str | None]:
    env = dict(base_env, AIGIT_NO_RUNNER="1", **({"AIGIT_NO_LIB": "1"} if mode == "no_lib" else {}))
    all_shas, per_ms, proc, err_msg, batch_s = [], [], None, None, 0.0
    if workload == "stream_land":
        proc = subprocess.Popen(
            [str(bin_path), "request", "--stream"], cwd=str(repo), env=env, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
        )
    try:
        t_batch0 = 0.0
        for i, (cid, ver, _, _) in enumerate(items):
            if i == warmup:
                t_batch0 = time.perf_counter()
            req = json.dumps({"protocol": qbench.PROTOCOL, "op": "enqueue", "change": cid, "version": ver}) + "\n"
            if proc is None:
                rc, out, err, dt = qbench.run_cmd([str(bin_path), "request"], repo, env, req)
                if rc != 0:
                    err_msg = f"enqueue_land rc={rc} stderr={err.strip()[:200]!r}"
                    break
            else:
                assert proc.stdin and proc.stdout
                t0 = time.perf_counter()
                proc.stdin.write(req)
                proc.stdin.flush()
                out = proc.stdout.readline()
                dt = (time.perf_counter() - t0) * 1000.0
                if not out:
                    err_msg = f"stream_land EOF at item {i}"
                    break
            try:
                d = json.loads(out)
            except Exception as exc:
                err_msg = f"invalid landing json: {exc}"
                break
            if not d.get("ok", False) or d.get("state") != "landed" or not qbench.is_hex40(d.get("candidate")):
                err_msg = f"unexpected landing reply: {d}"
                break
            all_shas.append(d["candidate"])
            if i >= warmup:
                per_ms.append(dt)
        if err_msg is None:
            batch_s = time.perf_counter() - t_batch0
    finally:
        if proc is not None and proc.stdin and proc.stderr:
            try:
                proc.stdin.close()
            except OSError:
                pass
            serr, rc = proc.stderr.read(), proc.wait(timeout=30)
            if err_msg is None and rc != 0:
                err_msg = f"stream_land exited rc={rc} stderr={serr.strip()[:200]!r}"
    if err_msg is not None:
        return 0.0, [], 0, err_msg
    vcnt, verr = verify_landed_git_commits(repo, base_env, start_main, items, all_shas)
    return (0.0, [], 0, verr) if verr else (batch_s, per_ms, vcnt - warmup, None)


def run_tp_case(
    tp_tpl: Path, start_main: str, items: list[tuple[str, str, str, str]], mode: str, workload: str,
    binaries: list[tuple[str, Path]], root: Path, base_env: dict[str, str],
    args: argparse.Namespace, failures: list[dict[str, Any]],
) -> dict[str, Any]:
    round_s: dict[str, list[float]] = {lbl: [] for lbl, _ in binaries}
    per_ms: dict[str, list[float]] = {lbl: [] for lbl, _ in binaries}
    verified, failed = {lbl: 0 for lbl, _ in binaries}, {lbl: 0 for lbl, _ in binaries}
    for r in range(args.tp_rounds):
        order = list(reversed(binaries)) if (len(binaries) == 2 and args.order == "alternate" and r % 2 == 1) else binaries
        for lbl, bp in order:
            work = root / f"tp-{mode}-{workload}-r{r}-{lbl}"
            shutil.copytree(tp_tpl, work)
            try:
                bs, pms, vcnt, err = _run_tp_round(bp, work, base_env, mode, workload, start_main, items, args.tp_warmup)
            finally:
                shutil.rmtree(work, ignore_errors=True)
            if err:
                failed[lbl] += 1
                failures.append({"section": "throughput", "phase": "measure", "binary": lbl,
                                 "mode": mode, "workload": workload, "round": r, "message": err})
            else:
                round_s[lbl].append(bs)
                per_ms[lbl].extend(pms)
                verified[lbl] += vcnt
    case: dict[str, Any] = {"mode": mode, "workload": workload, "timing_scope": "untraced_continuous_land"}
    for lbl, _ in binaries:
        rs = round_s[lbl]
        total_land = len(rs) * args.tp_landings
        tp_dist = dist_stats([args.tp_landings / s for s in rs if s > 0], sfx="")
        tp_dist["overall"] = round(total_land / sum(rs), 3) if sum(rs) > 0 else None
        case[lbl] = {
            "rounds": len(rs), "landings_per_round": args.tp_landings, "total_landings": total_land,
            "verified_git_commits": verified[lbl], "failed_rounds": failed[lbl],
            "throughput_landings_per_sec": tp_dist, "per_landing_ms": dist_stats(per_ms[lbl]),
            "round_elapsed_ms": dist_stats([s * 1000.0 for s in rs]),
        }
    if len(binaries) == 2:
        bt, ct = case["baseline"]["throughput_landings_per_sec"], case["candidate"]["throughput_landings_per_sec"]
        bp, cp = case["baseline"]["per_landing_ms"], case["candidate"]["per_landing_ms"]
        case["comparison"] = None if (bt["p50"] is None or ct["p50"] is None) else {
            "throughput_p50_delta": round(ct["p50"] - bt["p50"], 3), "throughput_p50_delta_pct": _pct(bt["p50"], ct["p50"]),
            "throughput_overall_delta": round(ct["overall"] - bt["overall"], 3) if (bt["overall"] and ct["overall"]) else None,
            "throughput_overall_delta_pct": _pct(bt["overall"], ct["overall"]),
            "per_landing_p50_delta_ms": round(cp["p50_ms"] - bp["p50_ms"], 3),
            "per_landing_p95_delta_ms": round(cp["p95_ms"] - bp["p95_ms"], 3),
        }
    return case


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        sections = qbench.parse_csv_choices(args.sections, ALL_SECTIONS, "--sections")
        counts = qbench.parse_counts(args.counts)
        modes = qbench.parse_csv_choices(args.modes, qbench.ALL_MODES, "--modes")
        lock_wls = qbench.parse_csv_choices(args.lock_workloads, ALL_LOCK_WORKLOADS, "--lock-workloads")
        tp_wls = qbench.parse_csv_choices(args.tp_workloads, ALL_TP_WORKLOADS, "--tp-workloads")
        if min(args.warmup, args.overhead_iters, args.tp_warmup) < 0 or min(args.rounds, args.iters, args.tp_rounds, args.tp_landings) < 1:
            raise ValueError("--warmup/--overhead-iters/--tp-warmup must be >= 0; rounds/iters/landings must be >= 1")
        binaries: list[tuple[str, Path]] = [("baseline", qbench.validate_binary(args.baseline, "baseline"))]
        if args.candidate is not None:
            binaries.append(("candidate", qbench.validate_binary(args.candidate, "candidate")))
    except ValueError as exc:
        qbench.emit_json({"ok": False, "schema_version": 1, "error": str(exc),
                          "failures": [{"phase": "args", "message": str(exc)}]}, args.out, args.compact)
        return 2

    failures, lock_cases, tp_cases, bin_info, env_info = [], [], [], {}, {}
    with tempfile.TemporaryDirectory(prefix="aigit-queue-lock-bench-") as tmp_str:
        root = Path(tmp_str)
        home, tmp_dir = root / "home", root / "tmp"
        (home / ".config").mkdir(parents=True)
        tmp_dir.mkdir()
        gc = home / ".gitconfig"
        gc.write_text("", encoding="utf-8")
        base_env = qbench.make_env(home, gc, tmp_dir)
        try:
            env_info = qbench.collect_env_info(root, base_env)
            for lbl, bp in binaries:
                bin_info[lbl] = {"path": str(bp), "version": qbench.must_run([str(bp), "--version"], root, base_env).strip()}
            if "lock" in sections:
                sver, use_sc = detect_strace(root, base_env, args.seccomp)
                env_info["strace_version"], env_info["strace_seccomp_bpf"] = sver, use_sc
                for count in counts:
                    tpl = qbench.setup_template_repo(root, base_env, binaries[0][1], count)
                    for mode in modes:
                        for wl in lock_wls:
                            lock_cases.append(run_lock_case(tpl, mode, wl, binaries, root, base_env, args, use_sc, failures))
            if "throughput" in sections:
                tp_tpl, start_main, items = setup_tp_template(root, base_env, binaries[0][1], args.tp_warmup + args.tp_landings)
                for mode in modes:
                    for wl in tp_wls:
                        tp_cases.append(run_tp_case(tp_tpl, start_main, items, mode, wl, binaries, root, base_env, args, failures))
        except Exception as exc:
            failures.append({"phase": "fatal", "message": str(exc)})

    report = {
        "ok": len(failures) == 0, "schema_version": 1, "measurement_notes": MEASUREMENT_NOTES,
        "environment": env_info, "binaries": bin_info, "lock_cases": lock_cases, "throughput_cases": tp_cases,
        "config": {
            "sections": sections, "counts": counts, "modes": modes, "lock_workloads": lock_wls, "tp_workloads": tp_wls,
            "warmup": args.warmup, "rounds": args.rounds, "iters": args.iters, "overhead_iters": args.overhead_iters,
            "tp_warmup": args.tp_warmup, "tp_rounds": args.tp_rounds, "tp_landings": args.tp_landings,
            "order": args.order, "seccomp": args.seccomp,
        },
        "failures": failures,
    }
    qbench.emit_json(report, args.out, args.compact)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
