"""Read one host's concatenated JSONL files from the subscription, daemon
and polling experiments. Keep individual samples and aggregate by run.
"""
import argparse
import json
from math import isclose
from pathlib import Path
from statistics import median

from multi_subscription import check


def values(xs):
    return f"{median(xs):.3f} [{min(xs):.3f}, {max(xs):.3f}]"


def groups(path):
    data = {"sub": [], "daemon": [], "poll": []}
    meta = {}
    for raw in path.read_text().splitlines():
        row = json.loads(raw)
        if "system" in row:
            if "multi" in row:
                key = "sub"
            elif "versions" in row:
                key = "daemon"
            else:
                key = "poll"
            check(meta.setdefault(key, row), row)
            block = []
            data[key].append(block)
        else:
            block.append(row)
    git, core, multi, versions = meta["daemon"]["versions"]
    for h in meta.values():
        check((h["system"], h["arch"]), (meta["poll"]["system"], meta["poll"]["arch"]))
    check((meta["sub"]["git"], meta["sub"]["multi"], meta["poll"]["version"]), (git, multi, core))
    print(path.name, meta["poll"]["system"], meta["poll"]["arch"], git, core, multi, versions)
    return data, {k: meta["sub"][k] for k in ("system", "arch", "git", "multi")}


def endpoints(plan, name, tip, rows, heads):
    batches = plan[name]
    check(rows, [(b["head"], b["objects"], b["save"]) for b in batches])
    position = 10
    for b in batches:
        check(b["base"], position)
        if b["save"]:
            position = b["head"]
    check(heads.setdefault(position, tip), tip)


def subscriptions(rows, plan, heads):
    samples = {name: [] for name in plan}
    tips = set()
    for sample in rows:
        name = sample["case"]
        check(sample["round"], len(samples[name]))
        batches = plan[name]
        actual = sample["rows"]
        endpoints(plan, name, sample["tip"],
                  [(a["head"], a["objects"], a["tracked_ms"] is not None) for a in actual], heads)
        sessions = sample["sessions"]
        sizes = []
        for b, row in zip(batches, actual):
            check(row["size"] > 0, b["objects"] > 0)
            if b["connect"]:
                sizes.append(0)
            sizes[-1] += row["size"]
        check([s["pack"] for s in sessions], sizes)
        for s in sessions:
            check(s["wire"] > s["pack"], True)
        pack = sum(s["pack"] for s in sessions)
        check(pack, sum(a["size"] for a in actual))
        if name == "idle":
            check(sample["idle_git"], {})
        else:
            tips.add(sample["tip"])
        samples[name].append(dict(
            objects=sum(a["objects"] for a in actual), pack=pack, wire=sum(s["wire"] for s in sessions),
            git=sum(sum(s["git"].values()) for s in sessions),
            cpu_ms=sum(s["server_cpu_ms"] for s in sessions),
            maxrss_mib=max(s["maxrss_mib"] for s in sessions),
            last_ms=actual[-1]["receive_ms"], oldest_ms=actual[-1]["oldest_ms"]))
    check(len(tips), 1)
    check(len({len(s) for s in samples.values()}), 1)
    print("subscription", len(samples["idle"]), "rounds, tip", *tips)
    for name, stats in samples.items():
        print(name, *(f"{k}={values([s[k] for s in stats])}" for k in stats[0]))


def linked(path, plan, heads, hosts):
    meta, *rows = map(json.loads, path.read_text().splitlines())
    # Match both ends to the host measurements, irrespective of CLI order.
    check(len(hosts), 2)
    check(hosts in ([meta["local"], meta["remote"]], [meta["remote"], meta["local"]]), True)
    check([(r["direction"], r["case"]) for r in rows],
          [(way, name) for way in ("out", "in") for name in plan])
    for sample in rows:
        endpoints(plan, sample["case"], sample["tip"],
                  [(a["head"], a["objects"], a["saved"]) for a in sample["rows"]], heads)
        for a in sample["rows"]:
            check(a["pack"] > 0, a["objects"] > 0)
    print("link", meta["local"]["system"], meta["remote"]["system"], len(rows), "cases")


def daemon(runs):
    first, later = [], []
    for run in runs:
        check(len(run), len(runs[0]))
        for i, row in enumerate(run[1:-1]):
            check(row["round"], i)
            check(set(row["visible_ms"]), {"east", "west"})
            (later if i else first).extend(row["visible_ms"].values())
    print("daemon", len(runs), "runs")
    for index, name in [(0, "idle"), (-1, "active")]:
        stats = [run[index][name] for run in runs]
        for s in stats:
            check(isclose(sum(s["cpu_ms_by_role"].values()), s["cpu_ms"], abs_tol=1e-6), True)
            check(isclose(s["percent"], s["cpu_ms"] / (10 * s["seconds"])), True)
        print(name, *(f"{k}={values([s[k] for s in stats])}"
                      for k in ("seconds", "cpu_ms", "percent", "rss_mib")))
        print(" processes", [s["processes"] for s in stats],
              "git", [sum(s["git"].values()) for s in stats])
        for role in ("center", "worker", "subscription"):
            times = [s["cpu_ms_by_role"][role] for s in stats]
            print(" ", role, "ms", values(times), "share %",
                  values([100 * v / s["cpu_ms"] for v, s in zip(times, stats)]))
    for name, times in [("first", first), ("later", later), ("all", first + later)]:
        print(" visible_ms", name, len(times), values(times))


def polling(rows):
    costs = {}
    check({r["hz"] for r in rows}, {0, 1, 10})
    check(len({sum(r["hz"] == hz for r in rows) for hz in (0, 1, 10)}), 1)
    for hz in sorted({r["hz"] for r in rows}):
        subset = [r for r in rows if r["hz"] == hz]
        check([r["round"] for r in subset], list(range(len(subset))))
        check({r["queries"] for r in subset}, {hz * 10})
        times = [r["cpu_ms"] for r in subset]
        costs[hz] = median(times)
        print("poll", hz, "Hz", len(times), "samples, cpu_ms", values(times))
    print("poll 10 to 1 Hz CPU reduction %", round(100 * (1 - costs[1] / costs[10]), 2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("plan", type=Path)
    parser.add_argument("hosts", type=Path, nargs="+")
    parser.add_argument("--link", type=Path)
    args = parser.parse_args()
    plan = json.loads(args.plan.read_text())
    heads = {}
    hosts = []
    for arg in args.hosts:
        data, host = groups(arg)
        hosts.append(host)
        sub, = data["sub"]
        poll, = data["poll"]
        subscriptions(sub, plan, heads)
        daemon(data["daemon"])
        polling(poll)
    if args.link:
        linked(args.link, plan, heads, hosts)
    check(len(set(heads.values())), len(heads))
