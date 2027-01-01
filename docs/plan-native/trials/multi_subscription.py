"""Replay the Lean subscription traces against the installed aigit-multi.

No AIGit center or user refs are used. The receiver below is an instrumented
Git client, not the daemon. CPU and RSS come from wait4 on the server only.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
from time import monotonic, sleep

BRANCH = "refs/heads/main"
WANT = dict(branch="main", candidate=None, machines=True, facts=True, drafts=True)
ACK = dict(protocol=3, event="received")


def check(actual, expected):
    if actual != expected:
        raise ValueError(f"{actual!r} != {expected!r}")


def environment(root):
    # Do not inherit the runner's Git config, repo, hooks, tracing, or center.
    env = dict(PATH=os.environ["PATH"], HOME=str(root), LC_ALL="C",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for who in ("AUTHOR", "COMMITTER"):
        env[f"GIT_{who}_NAME"] = "Subscription"
        env[f"GIT_{who}_EMAIL"] = "trial@example.invalid"
        env[f"GIT_{who}_DATE"] = "2027-01-01T00:00:00+00:00"
    return env


class Repo:
    def __init__(self, path, env):
        self.path = path
        self.env = env
        path.mkdir()
        self.git("init", "--bare", "-q", "-b", "main", "--object-format=sha1")

    def git(self, *args, data=None):
        return subprocess.check_output(["git", *args], input=data, env=self.env,
                                       cwd=self.path).decode().strip()

    def commit(self, number, parent):
        blob = self.git("hash-object", "-w", "--stdin", data=f"message {number}\n".encode())
        tree = self.git("mktree", data=f"100644 blob {blob}\tmessage\n".encode())
        parents = ["-p", parent] if parent else []
        return self.git("commit-tree", tree, *parents, "-m", f"round {number}")

    def verify(self, commits, number):
        tip = self.git("rev-parse", BRANCH)
        check(tip, commits[number])
        check(self.git("rev-list", "--reverse", tip).splitlines(),
              [commits[n] for n in range(10, number + 1)])
        for n in range(10, number + 1):
            check(self.git("show", f"{commits[n]}:message"), f"message {n}")
        self.git("fsck", "--strict", "--no-progress")


def git_starts(path):
    counts = Counter()
    if path.exists():
        for raw in path.read_text().splitlines():
            event = json.loads(raw)
            if event["event"] == "cmd_name":
                counts[event["name"]] += 1
    return counts


def check_batch(frame, payload, old, new, objects):
    check(frame["protocol"], 3)
    changes = {} if old == new else {BRANCH: {"old": old, "new": new}}
    check(frame["changes"], changes)
    check(len(payload), frame["pack_bytes"])
    if objects:
        check(payload[:4], b"PACK")
        check(int.from_bytes(payload[8:12], "big"), objects)
    else:
        check(payload, b"")


class Server:
    def __init__(self, source, trace, binary="aigit-multi", go=False):
        self.trace = trace
        env = dict(source.env, GIT_TRACE2_EVENT=str(trace))
        command = [binary, "wait", "--connected", "--", str(source.path)]
        if go:
            env["SSH_ORIGINAL_COMMAND"] = "aigit-multi wait --connected -- 'project.git'"
            command = [binary, "serve", str(source.path), "--machine", "trial",
                       "--name", "tester", "--email", "trial@example.invalid"]
        self.child = subprocess.Popen(
            command,
            cwd=source.path, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.up = self.down = self.pack = 0

    def line(self):
        raw = self.child.stdout.readline()
        self.down += len(raw)
        return json.loads(raw)

    def send(self, obj):
        raw = (json.dumps(obj, separators=(",", ":")) + "\n").encode()
        self.up += len(raw)
        self.child.stdin.write(raw)
        self.child.stdin.flush()

    def batch(self):
        frame = self.line()
        payload = self.child.stdout.read(frame["pack_bytes"])
        self.down += len(payload)
        self.pack += len(payload)
        return frame, payload

    def close(self):
        self.child.stdin.close()
        unexpected = self.child.stdout.read()
        self.child.stdout.close()
        _, status, usage = os.wait4(self.child.pid, 0)
        self.child.returncode = os.waitstatus_to_exitcode(status)
        check(self.child.returncode, 0)
        check(unexpected, b"")
        divisor = 1024 * 1024 if sys.platform == "darwin" else 1024
        return dict(server_cpu_ms=1000 * (usage.ru_utime + usage.ru_stime),
                    maxrss_mib=usage.ru_maxrss / divisor, git=git_starts(self.trace),
                    pack=self.pack, wire=self.up + self.down)


def replay(root, name, batches, idle_seconds, sender=Server):
    env = environment(root)
    source, dest = Repo(root / "source", env), Repo(root / "dest", env)
    commits = {}
    for n in range(10, 1 + max(b["head"] for b in batches)):
        commits[n] = source.commit(n, commits.get(n - 1))
    source.git("update-ref", BRANCH, commits[10])
    dest.git("fetch", "-q", str(source.path), f"{BRANCH}:{BRANCH}")
    sessions, rows, published = [], [], {}
    current = 10
    server = None
    try:
        for b in batches:
            base, head = b["base"], b["head"]
            if b["connect"]:
                if server:
                    # Drop the link with the previous ACK deliberately unsent.
                    sessions.append(server.close())
                    server = None
                else:
                    server = sender(source, root / "trace-0")
                    check(server.line(), dict(protocol=3, event="ready"))
            old = dest.git("rev-parse", BRANCH)
            check(old, commits[base])
            # The last change falls between reading the base and subscribing.
            # For later batches the previous acknowledgement is still held.
            for n in range(current + 1, head + 1):
                source.git("update-ref", BRANCH, commits[n], commits[n - 1])
                published[n] = monotonic()
            current = head
            if server is None:
                # A genuine offline interval. The receiver still has only
                # the last saved ref when the next connection is opened.
                server = sender(source, root / f"trace-{len(sessions)}")
                check(server.line(), dict(protocol=3, event="ready"))
            start = monotonic()
            if b["connect"]:
                server.send(dict(protocol=3, want=WANT, have={BRANCH: old}))
            else:
                server.send(ACK)
            frame, payload = server.batch()
            check_batch(frame, payload, old, commits[head], b["objects"])
            received = monotonic()
            if payload and b["save"]:
                dest.git("index-pack", "--stdin", "--fix-thin", "--strict", data=payload)
                dest.git("update-ref", BRANCH, commits[head], old)
            saved = monotonic()
            rows.append(dict(head=head, size=len(payload), objects=int.from_bytes(payload[8:12], "big"),
                             receive_ms=1000 * (received - start),
                             tracked_ms=1000 * (saved - start) if b["save"] else None,
                             oldest_ms=1000 * (received - published.get(base + 1, start))))
            check(dest.git("rev-parse", BRANCH), commits[head] if b["save"] else old)
        server.send(ACK)
        idle_git = None
        if name == "idle":
            before = git_starts(server.trace)
            sleep(idle_seconds)
            idle_git = git_starts(server.trace) - before
    finally:
        if server:
            sessions.append(server.close())
    dest.verify(commits, current)
    return dict(case=name, tip=commits[current], rows=rows, sessions=sessions, idle_git=idle_git)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("plan", type=Path)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--idle-seconds", type=float, default=5)
    args = parser.parse_args()
    cases = json.loads(args.plan.read_text())
    print(json.dumps(dict(system=platform.system(), arch=platform.machine(),
                          git=subprocess.check_output(["git", "--version"], text=True).strip(),
                          multi=subprocess.check_output(["aigit-multi", "--version"], text=True).strip(),
                          idle_seconds=args.idle_seconds)), flush=True)
    for i in range(args.rounds):
        # Rotate the order so every case can occupy every position.
        names = list(cases)
        pos = i % len(names)
        for name in names[pos:] + names[:pos]:
            with tempfile.TemporaryDirectory(prefix="multi-trial-") as tmp:
                result = replay(Path(tmp), name, cases[name], args.idle_seconds)
                print(json.dumps(dict(round=i, **result)), flush=True)


if __name__ == "__main__":
    main()
