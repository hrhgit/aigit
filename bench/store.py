#!/usr/bin/env python3
"""Compare release binaries on independent centers with real Git worktrees."""
from __future__ import annotations

import argparse
import collections
import hashlib
import itertools
import json
import math
import os
import platform
from pathlib import Path
import resource
import statistics
import sys
import tempfile
import threading
import time
import uuid

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from bench import collaboration as b
# collaboration removes the local queue.py from the import path first.
from concurrent.futures import ThreadPoolExecutor


def new_center(root, label, exe, n, warm):
    env = b.make_bin_env(root, label, exe)
    ws = b.make_workspace(root, label, exe, env, "lib", n)
    if warm:
        b.prep_workspace(ws, exe, env, "lib", "publish_path_conc", 3)
    return ws, env


def children():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def data_size(repo):
    directory = repo / ".git/aigit"
    return sum(p.stat().st_size for p in directory.glob("state.db*") if p.name != "state.db-shm")


def request(ws, exe, env, op, **args):
    return b.qb.run_request(exe, ws.repo, env, {"op": op, **args})


def verify_landings(entries, changes, replies, events, line):
    by_id = {entry["entry"]: entry for entry in entries}
    assert len(by_id) == len(replies) == len(changes)
    assert [entry["candidate"] for entry in entries] == line[:-1][::-1]
    assert [(e["data"]["to"], e["data"]["from"]) for e in events if e["kind"] == "main_advanced"] == list(
        zip(line, line[1:]))[::-1]
    by_change = {c["id"]: c for c in changes}
    published = {e["data"]["version"]: e["seq"] for e in events if e["kind"] == "version"}
    expected = {}
    for reply in replies:
        seen = reply["entry"]
        entry = by_id[seen["entry"]]
        assert all(entry[k] == seen[k] for k in ("version", "change", "candidate", "state", "main"))
        change = by_change[entry["change"]]
        assert change["latest_landed"]
        assert change["latest"]["commit"] == entry["version"]
        assert change["landing_count"] == len(change["landings"]) == 1
        row = change["landings"][0]
        assert row["live"] and row["version"] == entry["version"]
        assert row["main_commit"] == entry["candidate"]
        expected[entry["entry"]] = ["enqueued", "candidate", "landed"]
    assert len(expected) == len(entries)
    for event in events:
        kind, data = event["kind"], event["data"]
        if kind not in ("enqueued", "candidate", "landed"):
            continue
        entry = by_id[data["entry"]]
        assert event["change"] == entry["change"] and data["version"] == entry["version"]
        assert event["seq"] > published[data["version"]]
        assert expected[data["entry"]].pop(0) == kind
        if kind == "candidate":
            assert data["candidate"] == entry["candidate"] and data["main"] == entry["main"]
        if kind == "landed":
            assert data["main"] == entry["candidate"]
    assert not any(expected.values())


def verify(ws, exe, env, op, token, results, cursor):
    n = len(results)
    data_dir = ws.repo / ".git/aigit"
    for path in ["publish-pending", "enqueue-pending"]:
        assert not list((data_dir / path).glob("*")), path
    for i, item in enumerate(results):
        assert item["code"] == 0 and item["reply"]["ok"], item
        assert not item["reply"].get("warnings"), item
        assert (ws.workdirs[i] / f"w{i:02d}.txt").read_text() == ws.expected[i]

    # Ask for the already-durable suffix first, before a normal read could flush it.
    events = request(ws, exe, env, "events", since=cursor, on_disk=True, limit=100000)["events"]
    assert [e["seq"] for e in events] == list(range(cursor + 1, cursor + len(events) + 1))
    versions = [e for e in events if e["kind"] == "version"]
    ids = {e["data"]["version"] for e in versions}
    assert len(ids) == len(versions)
    fields = ["landings", "versions"] if op == "land" else []
    changes = request(ws, exe, env, "changes", all=True, **{"with": fields})["changes"]
    assert len(changes) == n
    latest = {c["latest"]["commit"] for c in changes}
    # A directory landing on an advanced main can publish a second version.
    rows = [(c["id"], v) for c in changes for v in (c["versions"] if op == "land" else [c["latest"]])]
    assert len(rows) == len(versions)
    assert {(cid, v["commit"], v["seq"], v["base"], v["tree"]) for cid, v in rows} == {
        (e["change"], e["data"]["version"], e["data"]["seq"], e["data"]["base"], e["data"]["tree"])
        for e in versions
    }
    if op != "land":
        assert len(ids) == n and latest == ids == {r["reply"]["published"] for r in results}
        return [], len(versions)
    for item in results:
        assert item["reply"]["entry"]["state"] == "landed" and "work_error" not in item["reply"]
    entries = request(ws, exe, env, "queue", all=True)["entries"]
    assert len(entries) == n and all(e["state"] == "landed" for e in entries)
    assert latest == {e["version"] for e in entries}
    assert request(ws, exe, env, "main", on_disk=True)["wanted"] == 0
    candidates = {e["candidate"] for e in entries}
    assert len(candidates) == n
    kinds = [e["kind"] for e in events if e["kind"] in ("enqueued", "candidate", "landed", "main_advanced")]
    assert collections.Counter(kinds) == dict.fromkeys(("enqueued", "candidate", "landed", "main_advanced"), n)
    line = b.qb.must_run(["git", "rev-list", "--first-parent", "refs/aigit/main"], ws.repo, env).splitlines()
    assert len(line) == n + 1 and set(line[:-1]) == candidates
    verify_landings(entries, changes, [r["reply"] for r in results], events, line)
    assert all(v["base"] in line for _, v in rows)
    content = b.qb.must_run(["git", "grep", "-F", token, "refs/aigit/main", "--", "w*.txt"], ws.repo, env)
    expected = [f"refs/aigit/main:w{i:02d}.txt:{ws.expected[i].strip()}" for i in range(n)]
    assert sorted(content.splitlines()) == sorted(expected)
    batches = [len(list(group)) for kind, group in itertools.groupby(kinds) if kind == "enqueued"]
    return batches, len(versions)


def wave(ws, exe, env, label, op, turn):
    n = len(ws.workdirs)
    token = uuid.uuid4().hex[:12]
    for i in range(n):
        b.write_wd(ws, i, f"{op}-{i}-{token}\n")
    cursor = request(ws, exe, env, "main", on_disk=True)["last_event"]
    size_before = data_size(ws.repo)
    started = []
    barrier = threading.Barrier(n, action=lambda: started.append(time.perf_counter()))

    def task(i):
        args = ["publish", "--path", f"w{i:02d}.txt"] if op == "publish" else [op]
        barrier.wait()
        code, reply, err, ms = b.aigit_json(exe, ws.workdirs[i], env, *args)
        return dict(code=code, reply=reply, err=err, ms=ms)

    before = children()
    with ThreadPoolExecutor(n) as pool:
        results = list(pool.map(task, range(n)))
    wall = time.perf_counter() - started[0]
    cpu = children() - before
    if op == "land":
        time.sleep(min(1.5, 0.08 + n * 0.015))
    size = data_size(ws.repo)
    batches, versions = verify(ws, exe, env, op, token, results, cursor)
    if op == "land":
        b.settle_queue_run(exe, ws.repo, env)
    print(op, n, turn, label, f"{n/wall:.2f}/s", f"{wall:.3f}s", "batches", batches, flush=True)
    return dict(op=op, n=n, turn=turn, label=label, wall=wall, cpu=cpu, batches=batches, versions=versions,
                size=size, before=size_before, ms=[r["ms"] for r in results],
                logs=[r["err"] for r in results if r["err"]])


def summarize(rows):
    summary = []
    for op, n, label in sorted({(r["op"], r["n"], r["label"]) for r in rows}):
        waves = [r for r in rows if (r["op"], r["n"], r["label"]) == (op, n, label)]
        ms = sorted(t for wave in waves for t in wave["ms"])
        wall = sum(w["wall"] for w in waves)
        summary.append(dict(op=op, n=n, label=label, rounds=len(waves), commands=len(ms),
                            throughput=len(ms)/wall, avg_wave_s=wall/len(waves),
                            p50_ms=statistics.median(ms), p95_ms=ms[math.ceil(len(ms)*0.95)-1],
                            child_cpu_ms=1000*sum(w["cpu"] for w in waves)/len(ms),
                            max_bytes=max(w["size"] for w in waves),
                            versions=sum(w["versions"] for w in waves),
                            wave_rates=[n/w["wall"] for w in waves]))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sqlite", type=Path)
    parser.add_argument("native", type=Path)
    parser.add_argument("--baseline", type=Path, help="optional prior release before common optimizations")
    parser.add_argument("--counts", default="1,8,16,32,64,128")
    parser.add_argument("--ops", default="publish,sync,land")
    parser.add_argument("--rounds", type=int, help="override the number of waves at each concurrency")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    binaries = [(label, getattr(args, label).resolve()) for label in ("sqlite", "native")]
    if args.baseline:
        binaries.append(("baseline", args.baseline.resolve()))
    system = dict(kernel=platform.release(), cpus=os.cpu_count(), python=platform.python_version())
    hashes = {label: hashlib.sha256(exe.read_bytes()).hexdigest() for label, exe in binaries}
    assert len(set(hashes.values())) == len(hashes)
    rows = []
    operations = args.ops.split(",")
    for n in map(int, args.counts.split(",")):
        with tempfile.TemporaryDirectory(prefix="aigit-store-") as tmp:
            warm = {}
            for op in operations:
                assert op in ("publish", "sync", "land")
                rounds = args.rounds or default_rounds(op, n)
                for turn in range(rounds):
                    start = turn % len(binaries)
                    order = binaries[start:] + binaries[:start]
                    for label, exe in order:
                        if op == "land":
                            with tempfile.TemporaryDirectory(dir=tmp) as fresh:
                                ws, env = new_center(Path(fresh), label, exe, n, False)
                                row = wave(ws, exe, env, label, op, turn)
                        else:
                            if label not in warm:
                                warm[label] = new_center(Path(tmp), label, exe, n, True)
                            ws, env = warm[label]
                            row = wave(ws, exe, env, label, op, turn)
                        rows.append(row)
                        result = dict(system=system, sha256=hashes, summary=summarize(rows), waves=rows)
                        args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2))


def default_rounds(op, count):
    if op == "land":
        return {1: 32, 8: 8, 16: 8, 32: 6, 64: 4, 128: 4}.get(count, 4)
    return {1: 50, 8: 14, 16: 12, 32: 10, 64: 8, 128: 6}.get(count, 6)


if __name__ == "__main__":
    main()
