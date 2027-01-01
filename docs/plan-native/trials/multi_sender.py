"""Run the Lean Trials and sender regressions against two local source builds."""
import argparse
from functools import partial
import json
from pathlib import Path
import random
import select
import struct
import tempfile
from time import monotonic, sleep

from multi_subscription import (ACK, BRANCH, WANT, Repo, Server, check, check_batch,
                                environment, git_starts, replay)


def mac_idle(root, sender):
    """Sample the sender alone during a quiet interval on macOS."""
    import ctypes
    lib = ctypes.CDLL("/usr/lib/libproc.dylib")

    def syscalls(pid):
        # PROC_PIDTASKINFO, struct proc_taskinfo.pti_syscalls_unix (sys/proc_info.h).
        record = struct.Struct("6Q12i")
        buf = ctypes.create_string_buffer(record.size)
        check(lib.proc_pidinfo(pid, 4, 0, buf, record.size), record.size)
        return record.unpack(buf)[13]

    source = Repo(root / "source", environment(root))
    base = source.commit(10, None)
    source.git("update-ref", BRANCH, base)
    refs = {f"refs/aigit/v/d{i}/{base}": base for i in range(128)}
    commands = "".join(f"create {ref} {base}\n" for ref in refs)
    source.git("update-ref", "--stdin", data=commands.encode())
    server = sender(source, root / "trace")
    check(server.line(), dict(protocol=3, event="ready"))
    server.send(dict(protocol=3, want=WANT, have={BRANCH: base, **refs}))
    check_batch(*server.batch(), base, base, 0)
    server.send(ACK)
    sleep(1)
    git = git_starts(server.trace)
    before = syscalls(server.child.pid)
    sleep(5)
    calls = syscalls(server.child.pid) - before
    check(git_starts(server.trace) - git, {})
    return dict(case="mac_idle", syscalls=calls, sessions=[server.close()])


def last_write(source, dest, commits, server, result):
    base, first = commits[10], commits[11]
    check_batch(*server.batch(), base, base, 0)
    server.send(ACK)
    sleep(.4)
    directory = "refs/aigit/v/late"
    (source.path / directory).mkdir(parents=True)
    sleep(.6)  # Let the sender see the empty directory before its only write.
    ref = f"{directory}/{first}"
    source.git("update-ref", ref, first)
    start = monotonic()
    if not select.select([server.child.stdout], [], [], 5)[0]:
        server.close()
        raise AssertionError("no notification for last ref in new directory")
    frame, pack = server.batch()
    result["ms"] = (monotonic() - start) * 1000
    change = dict(old=None, new=first)
    check(frame, dict(protocol=3, changes={ref: change}, pack_bytes=len(pack)))
    dest.git("index-pack", "--stdin", "--fix-thin", "--strict", data=pack)
    dest.git("update-ref", BRANCH, first, base)
    server.send(ACK)
    result["sessions"].append(server.close())
    dest.verify(commits, 11)
    return result


def drain_bulk(source, dest, commits, server, result):
    base, first, last = commits[10], commits[11], commits[12]
    frame = server.line()
    source.git("update-ref", BRANCH, last)
    start = monotonic()
    pack = bytearray()
    while len(pack) < frame["pack_bytes"]:
        chunk = server.child.stdout.read(min(65536, frame["pack_bytes"] - len(pack)))
        if not chunk:
            raise EOFError()
        pack.extend(chunk)
        sleep(max(0, start + len(pack) / (8 * 1024 * 1024) - monotonic()))
    server.down += len(pack)
    server.pack += len(pack)
    check_batch(frame, pack, base, first, 3)
    dest.git("index-pack", "--stdin", "--fix-thin", "--strict", data=pack)
    dest.git("update-ref", BRANCH, first, base)
    check(bool(select.select([server.child.stdout], [], [], 0)[0]), False)
    result.update(bulk=len(pack), ack_ms=(monotonic() - start) * 1000)
    server.send(ACK)
    return start


def extra(root, sender, name, baseline):
    env = environment(root)
    source, dest = Repo(root / "source", env), Repo(root / "dest", env)
    base = source.commit(10, None)
    source.git("update-ref", BRANCH, base)
    dest.git("fetch", "-q", str(source.path), f"{BRANCH}:{BRANCH}")
    if name == "blocked":
        data = random.Random(28291).randbytes(4 * 1024 * 1024)
        blob = source.git("hash-object", "-w", "--stdin", data=data)
        tree = source.git("mktree", data=f"100644 blob {blob}\tbulk\n".encode())
        first = source.git("commit-tree", tree, "-p", base, "-m", "bulk")
    else:
        first = source.commit(11, base)
    last = source.commit(12, first)
    commits = {10: base, 11: first, 12: last}
    sessions = []
    result = dict(case=name, sessions=sessions)

    def connect():
        server = sender(source, root / f"trace-{len(sessions)}")
        check(server.line(), dict(protocol=3, event="ready"))
        old = dest.git("rev-parse", BRANCH)
        server.send(dict(protocol=3, want=WANT, have={BRANCH: old}))
        return server

    def save(payload):
        if payload:
            dest.git("index-pack", "--stdin", "--fix-thin", "--strict", data=payload)

    if name == "aliases":
        refs = [f"refs/aigit/v/group-{i}/{first}" for i in range(512)]
        counts = []
        for i, op in enumerate(["create", "delete", "create"]):
            commands = "".join(f"{op} {ref} {first}\n" for ref in refs)
            source.git("update-ref", "--stdin", data=commands.encode())
            if i == 0:
                server = connect()
            else:
                server.send(ACK)
            frame, pack = server.batch()
            change = dict(old=first, new=None) if op == "delete" else dict(old=None, new=first)
            check(frame, dict(protocol=3, changes=dict.fromkeys(refs, change), pack_bytes=len(pack)))
            save(pack)
            dest.git("cat-file", "-e", first + "^{commit}")
            counts.append(int.from_bytes(pack[8:12], "big"))
            if not counts[-1]:
                check(pack, b"")
        check(counts, [3, 0, 3 if baseline else 0])
        result["objects"] = counts + [3]
        source.git("update-ref", BRANCH, last)
        server.send(ACK)
        old, objects = base, 3
    elif name == "last_write":
        return last_write(source, dest, commits, connect(), result)
    elif name == "after_ack":
        source.git("update-ref", BRANCH, first)
        server = connect()
        frame, pack = server.batch()
        check_batch(frame, pack, base, first, 3)
        save(pack)
        server.send(ACK)
        sessions.append(server.close())  # Receipt sent, tracking ref still at 10.
        source.git("update-ref", BRANCH, last)
        server = connect()
        old, objects = base, 6
    else:
        source.git("update-ref", BRANCH, first)
        server = connect()
        start = drain_bulk(source, dest, commits, server, result)
        old, objects = first, 3
    frame, pack = server.batch()
    if name == "blocked":
        result["total_ms"] = (monotonic() - start) * 1000
    check_batch(frame, pack, old, last, objects)
    save(pack)
    dest.git("update-ref", BRANCH, last, old)
    server.send(ACK)
    if name == "aliases":
        sleep(1)
    sessions.append(server.close())
    if name == "blocked":
        check(dest.git("rev-list", "--reverse", BRANCH).splitlines(), list(commits.values()))
        check(dest.git("show", "HEAD:message"), "message 12")
        check(dest.git("rev-parse", "HEAD^:bulk"), blob)
        dest.git("fsck", "--strict", "--no-progress")
    else:
        dest.verify(commits, 12)
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("plan", type=Path)
    parser.add_argument("--rust", type=Path, required=True)
    parser.add_argument("--go", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--baseline", action="store_true")
    parser.add_argument("--case", action="append")
    args = parser.parse_args()
    plan = json.loads(args.plan.read_text())
    cases = args.case or [*plan, "aliases", "after_ack", "blocked"]
    if not args.case and not args.baseline:
        cases.append("last_write")
    for name in cases:
        if name not in plan and name not in ("aliases", "after_ack", "blocked", "last_write", "mac_idle"):
            parser.error(f"unknown case {name}")
    for i in range(args.rounds):
        pos = i % len(cases)
        for name in cases[pos:] + cases[:pos]:
            for kind, binary in (("rust", args.rust), ("go", args.go)):
                sender = partial(Server, binary=binary.resolve(), go=kind == "go")
                with tempfile.TemporaryDirectory(prefix="sender-") as tmp:
                    root = Path(tmp)
                    if name in plan:
                        result = replay(root, name, plan[name], 5, sender)
                    elif name == "mac_idle":
                        result = mac_idle(root, sender)
                    else:
                        result = extra(root, sender, name, args.baseline)
                    if name == "idle":
                        check(result["idle_git"], {})
                    print(json.dumps(dict(round=i, sender=kind, **result)), flush=True)


if __name__ == "__main__":
    main()
