"""Run two real foreground sync workers on one host with an isolated bare repo.

Sample their process trees at quiet boundaries, counting already reaped CPU.
Measure publish-to-visible time by querying the other center for the exact ID.
Trace Git only in the measured workers. The observer and editor are separate.
"""
import argparse
from collections import Counter
from contextlib import ExitStack
import ctypes
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
from time import monotonic, sleep

from multi_subscription import BRANCH, Repo, check, environment, git_starts


def usage(pid):
    """CPU seconds of this process + waited-for children, current RSS bytes."""
    if sys.platform == "darwin":
        # rusage_info_v2. CPU counters are mach absolute time units.
        info = (ctypes.c_uint64 * 20)()
        scale = (ctypes.c_uint32 * 2)()
        check(ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage(pid, 2, ctypes.byref(info)), 0)
        check(ctypes.CDLL(None).mach_timebase_info(ctypes.byref(scale)), 0)
        ticks = sum(info[i] for i in (2, 3, 12, 13))
        return ticks * scale[0] / scale[1] / 1e9, info[8]
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    ticks = sum(map(int, fields[11:15]))
    return ticks / os.sysconf("SC_CLK_TCK"), int(fields[21]) * os.sysconf("SC_PAGE_SIZE")


def sample(machines):
    table = {}
    for row in subprocess.check_output(["ps", "-Aww", "-o", "pid=,ppid=,comm="],
                                       text=True).splitlines():
        pid, ppid, name = row.split(None, 2)
        table[int(pid)] = int(ppid), Path(name).name
    roots = {m.child.pid for m in machines}
    members = set(roots)
    while more := {p for p, (parent, _) in table.items() if parent in members} - members:
        members.update(more)
    processes = Counter(table[p][1] for p in members)
    if processes != Counter({"aigit": len(roots), "aigit-multi": 2 * len(roots)}):
        # A short-lived helper is still running. Take the next quiet sample
        # after the parent has collected it, so we never count it twice.
        return None
    stats = {pid: usage(pid) for pid in members}
    roles = {pid: ("worker" if pid in roots else
                   "center" if table[pid][1] == "aigit" else "subscription")
             for pid in members}
    return dict(cpu={pid: stats[pid][0] for pid in members}, roles=roles,
                rss_mib=sum(s[1] for s in stats.values()) / 2**20, processes=processes,
                git=sum((git_starts(m.trace) for m in machines), Counter()))


class Center:
    def __init__(self, root, source, name):
        self.name = name
        self.path = root / name
        self.trace = root / f"{name}.trace"
        self.work = root / f"work-{name}"
        self.env = dict(environment(root), AIGIT_NO_RUNNER="1",
                        GIT_CONFIG_GLOBAL=str(root / "config"))
        self.path.mkdir()
        self.call("git", "clone", "-q", "--no-local", str(source.path), ".")
        self.call("git", "config", "aigit.machineName", name)
        self.call("aigit", "init", "--json")
        self.call("aigit", "queue", "run", "--json")
        self.call("aigit", "connect", str(self.work), "--json")
        self.identity = self.request(dict(op="main"))["machine"]
        for key, value in [("aigit.onEvent", "multi"), ("aigit.status", "multi"),
                           ("aigit-multi.remote", "origin"), ("aigit-multi.notify", "true")]:
            self.call("git", "config", key, value)

    def call(self, *args, cwd=None, data=None):
        return subprocess.check_output(args, input=data, env=self.env,
                                       cwd=cwd or self.path, text=True).strip()

    def request(self, body):
        result = json.loads(self.call("aigit", "request", data=json.dumps(dict(protocol=2, **body))))
        check(result["ok"], True)
        return result

    def start(self):
        self.child = subprocess.Popen(["aigit-multi", "run"], env=dict(
            self.env, GIT_TRACE2_EVENT=str(self.trace)), cwd=self.path, stdout=subprocess.DEVNULL)

    def status(self):
        check(self.child.poll(), None)
        status = json.loads(self.call("aigit-multi", "status", "--json"))
        check(status["ok"], True)
        if status.get("error"):
            raise RuntimeError(status["error"])
        return status

    def settle(self):
        while True:
            s = self.status()
            # The first status may precede registration of origin.
            origin = s["subscriptions"].get("origin")
            if origin and origin["mode"] == "listening" and not s["current_round"]:
                return
            sleep(.1)

    def stop(self):
        self.call("git", "config", "aigit-multi.paused", "true")
        check(self.child.wait(), 0)

    def publish(self, n):
        body = f"edit by {self.name} {n}"
        (self.work / "message").write_text(body + "\n")
        s = json.loads(self.call("aigit", "publish", "--json", cwd=self.work))["status"]
        return dict(start=monotonic(), commit=s["version"]["commit"], id=s["change"]["id"],
                    body=body, owner=self.identity)

    def visible(self, target):
        changes = self.request({"op": "changes", "ids": [target["id"]],
                                "with": ["dir", "conflicts"]})["changes"]
        check(len(changes), 1)
        if changes[0].get("error") == "not_found":
            return None
        check(changes[0]["ok"], True)
        if changes[0]["latest"]["commit"] != target["commit"]:
            return None
        elapsed = (monotonic() - target["start"]) * 1000
        check(changes[0]["dir"]["machine"], target["owner"])
        check(self.call("git", "show", target["commit"] + ":message"), target["body"])
        return elapsed


def ready(machines):
    while True:
        for m in machines:
            m.settle()
        result = sample(machines)
        if result is not None:
            return result
        sleep(.1)


def diff(start, end, elapsed):
    seconds = sum(end["cpu"].values()) - sum(start["cpu"].values())
    breakdown = Counter()
    if start["roles"] == end["roles"]:
        for pid, role in end["roles"].items():
            breakdown[role] += (end["cpu"][pid] - start["cpu"][pid]) * 1000
    return dict(seconds=elapsed, cpu_ms=1000 * seconds, percent=100 * seconds / elapsed,
                cpu_ms_by_role=breakdown,
                rss_mib=end["rss_mib"], processes=end["processes"],
                git=end["git"] - start["git"])


def setup(root):
    # ConfigWatch observes the global file. A device such as /dev/null can
    # change its timestamp on unrelated writes and trigger reconnections.
    (root / "config").write_text("[user]\n name = Trial\n email = trial@example.invalid\n")
    source = Repo(root / "origin.git", environment(root))
    base = source.commit(10, None)
    source.git("update-ref", BRANCH, base)
    return source, base


def test(root, idle, rounds):
    source, base = setup(root)
    machines = [Center(root, source, name) for name in ("east", "west")]
    check(len(set(m.identity for m in machines)), 2)
    with ExitStack() as cleanup:
        for m in machines:
            check(json.loads(m.call("aigit-multi", "run", "--once", "--json"))["ok"], True)
        for m in machines:
            m.start()
            cleanup.callback(m.stop)
        for m in machines:
            m.settle()
        # Allow the initial exchange and the default 2s push interval to finish.
        sleep(3)
        before = ready(machines)
        start = monotonic()
        sleep(idle)
        after = ready(machines)
        print(json.dumps({"idle": diff(before, after, monotonic() - start)}), flush=True)
        start = monotonic()
        for n in range(rounds):
            updates = [m.publish(n) for m in machines]
            todo = dict(zip(reversed(machines), updates))
            delays = {}
            while todo:
                for m, wanted in list(todo.items()):
                    delay = m.visible(wanted)
                    if delay is not None:
                        delays[m.name] = delay
                        del todo[m]
                    else:
                        check(m.child.poll(), None)
                if todo:
                    sleep(.02)
            print(json.dumps(dict(round=n, visible_ms=delays)), flush=True)
        last = ready(machines)
        print(json.dumps({"active": diff(after, last, monotonic() - start)}), flush=True)
        for m, edit in zip(machines, updates):
            check((m.work / "message").read_text(), edit["body"] + "\n")
            check(m.call("git", "rev-parse", "refs/aigit/main"), base)
            events = m.request(dict(op="events", since=0, kinds=["conflict_found"]))["events"]
            check(any("message" in e["data"]["paths"] for e in events), True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--idle-seconds", type=float, default=65)
    args = parser.parse_args()
    print(json.dumps(dict(system=platform.system(), arch=platform.machine(),
                          versions=[subprocess.check_output([binary, "--version"], text=True).strip()
                                    for binary in ("git", "aigit", "aigit-multi", "aigit-versions")])),
          flush=True)
    with tempfile.TemporaryDirectory(prefix="multi-centers-") as tmp:
        test(Path(tmp), args.idle_seconds, args.rounds)


if __name__ == "__main__":
    main()
