"""Isolate the idle cost of the exact main_info(true) request on one stream."""
import json
from pathlib import Path
import platform
import subprocess
import tempfile
from time import monotonic, sleep

from multi_daemon import Center, check, setup, usage


def ask(p):
    p.stdin.write('{"op":"main","on_disk":true,"protocol":2}\n')
    p.stdin.flush()
    result = json.loads(p.stdout.readline())
    check(result["ok"], True)
    return result["main"], result["last_event"], result["machine"]


def measure(p, baseline, frequency, duration):
    before = usage(p.pid)[0]
    start = monotonic()
    count = duration * frequency
    for i in range(count):
        due = start + (i + 1) / frequency
        if (delay := due - monotonic()) > 0:
            sleep(delay)
        check(ask(p), baseline)
    if count == 0:
        sleep(duration)
    cpu, rss = usage(p.pid)
    return dict(hz=frequency, queries=count, elapsed=monotonic() - start,
                cpu_ms=(cpu - before) * 1000, rss_mib=rss / 2**20)


def main(root):
    source, base = setup(root)
    m = Center(root, source, "east")
    print(json.dumps(dict(system=platform.system(), arch=platform.machine(),
                          version=m.call("aigit", "--version"))), flush=True)
    with subprocess.Popen(["aigit", "request", "--stream"], cwd=m.path, env=m.env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as p:
        initial = ask(p)
        check(initial[0], base)
        check(initial[2], m.identity)
        rates = [0, 1, 10]
        for n in range(len(rates)):
            for hz in rates[n:] + rates[:n]:
                print(json.dumps(dict(round=n, **measure(p, initial, hz, 10))), flush=True)
        check(ask(p), initial)
    check(p.returncode, 0)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="multi-poll-") as tmp:
        main(Path(tmp))
