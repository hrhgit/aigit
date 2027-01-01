"""Compare source-built versions binaries on copies of one local receive fixture."""

import argparse
import collections
import json
import os
from pathlib import Path
import resource
import shutil
import statistics
import subprocess
import tempfile
import time


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def fixture(repo, env, aigit, peers, drafts):
    def git(*args, data=None):
        return subprocess.check_output(
            ["git", *args], cwd=repo, env=env, input=data
        ).decode().strip()

    def commit(tree, title, parent=None):
        args = ["-p", parent] if parent else []
        return git("commit-tree", tree, *args, "-m", title)

    def blob(data):
        return git("hash-object", "-w", "--stdin", data=data)

    git("init", "-q", "-b", "main")
    (repo / "shared.txt").write_text("original\n")
    git("add", ".")
    git("commit", "-qm", "base")
    subprocess.run([aigit, "init", "--json"], cwd=repo, env=env,
                   check=True, stdout=subprocess.DEVNULL)
    main = git("rev-parse", "refs/aigit/main")
    tree = git("rev-parse", main + "^{tree}")
    base = commit(tree, "not on the receiving trunk", main)
    shared_pin = commit(tree, "draft\n\nAigit-Change: 0000000000000001", base)
    prefix = "refs/aigit/remote/origin/v/"
    sources, refs, expected = {}, [], {}
    for peer in range(peers):
        machine = f"peer-{peer:04d}"
        changes = {}
        for draft in range(drafts):
            change = f"{1 + peer * drafts + draft:016x}"
            version = commit(tree, f"draft\n\nAigit-Change: {change}", base)
            changes[change] = {"latest": version}
            ref = f"{prefix}{change}/{version}"
            expected[ref] = version
            if draft % 2 == 0:
                refs.append((ref, version))
        offer = encode({"changes": changes, "landed": {}, "pins": [shared_pin]})
        part = git("hash-object", "-w", "-t", "commit", "--stdin", data=(
            f"tree {tree}\n"
            "author Fixture <fixture@example.invalid> 1700000000 +0000\n"
            "committer Fixture <fixture@example.invalid> 1700000000 +0000\n"
            "aigit-part ".encode() + offer + b"\n\nfixture\n"
        ))
        sheet = encode({
            "format": 2, "machine": machine, "name": machine, "site": machine,
            "seq": 1, "written": 1, "branch": "main", "main": main,
            "synced_shared": main, "merge_rules": "", "versions": [part],
        })
        sheet_tree = git("mktree", data=f"100644 blob {blob(sheet)}\tmanifest.json\n".encode())
        oid = commit(sheet_tree, machine, part)
        sources[machine] = oid
        refs.append((f"refs/aigit/remote/origin/machines/{machine}", oid))
        expected[f"{prefix}pin-{machine}/{shared_pin}"] = shared_pin
    git("update-ref", "--stdin", data="".join(f"update {ref} {oid}\n" for ref, oid in refs).encode())
    request = encode({
        "protocol": 1, "op": "receive", "machine": "receiver", "main": main,
        "remote": "origin", "sources": sources, "targets": list(sources.items()),
    })
    return request, expected


def receive(binary, repo, env, request, expected, work, trace=None):
    if trace:
        env = dict(env, GIT_TRACE2_EVENT=str(trace))
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic()
    out = subprocess.check_output([binary, "multi-facts", "--json"],
                                  cwd=repo, env=env, input=request)
    wall = time.monotonic() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = after.ru_utime - before.ru_utime + after.ru_stime - before.ru_stime
    result = json.loads(out)["result"]
    assert result["waiting"] == work and not result["published"] and not result["peer_errors"], result
    assert all(not update["complete"] for _, update in result["applied_updates"]), result
    # Keep result verification and preparation out of both timings and process counts.
    if trace:
        env.pop("GIT_TRACE2_EVENT")
    refs = subprocess.check_output(
        ["git", "for-each-ref", "--format=%(refname) %(objectname)", "refs/aigit/remote/origin/v/"],
        cwd=repo, env=env, text=True
    )
    assert dict(line.split() for line in refs.splitlines()) == expected
    assert (repo / "shared.txt").read_text() == "original\n"
    return cpu, wall


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "after", "aigit"):
        parser.add_argument(name, type=lambda file: str(Path(file).resolve()))
    parser.add_argument("--sizes", default="1,8,32,128", help="peer counts")
    parser.add_argument("--drafts", default=8, type=int)
    parser.add_argument("--repeat", default=5, type=int)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="versions-measure-") as directory:
        root = Path(directory)
        env = dict(os.environ, AIGIT_EXE=args.aigit, GIT_CONFIG_NOSYSTEM="1",
                   GIT_CONFIG_GLOBAL=os.devnull, AIGIT_NO_SERVICE="1", AIGIT_NO_RUNNER="1",
                   GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="fixture@example.invalid",
                   GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid",
                   GIT_AUTHOR_DATE="1700000000 +0000", GIT_COMMITTER_DATE="1700000000 +0000")
        for key in list(env):
            if key.startswith(("GIT_CONFIG_", "GIT_TRACE")) and key not in {
                "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM"
            }:
                del env[key]
        for peers in map(int, args.sizes.split(",")):
            seed = root / "seed"
            seed.mkdir()
            request, refs = fixture(seed, env, args.aigit, peers, args.drafts)
            samples = {"before": [], "after": []}
            for run in range(args.repeat + 1):
                for idx, label in enumerate(("before", "after")):
                    # Alternate order and use a fresh copy for each process.
                    if run % 2:
                        label = ("after", "before")[idx]
                    repo = root / "run"
                    shutil.copytree(seed, repo)
                    trace = root / f"{peers}-{label}.jsonl" if run == 0 else None
                    samples[label].append(receive(
                        getattr(args, label), repo, env, request, refs, peers * args.drafts, trace
                    ))
                    shutil.rmtree(repo)
            for label, rows in samples.items():
                trace = root / f"{peers}-{label}.jsonl"
                counts = collections.Counter(
                    entry["name"] for line in trace.read_text().splitlines()
                    if (entry := json.loads(line))["event"] == "cmd_name"
                )
                cpu, wall = (statistics.median(column) for column in zip(*rows[1:]))
                print(f"{peers:3} x {args.drafts}  {label:6} git={sum(counts.values()):4} "
                      f"cpu={cpu:.4f}s wall={wall:.4f}s {dict(sorted(counts.items()))}", flush=True)
            shutil.rmtree(seed)


if __name__ == "__main__":
    main()
