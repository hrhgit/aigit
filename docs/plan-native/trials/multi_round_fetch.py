"""Compare two source-built multi binaries against identical temporary repositories."""
import collections
import json
import os
from pathlib import Path
import shlex
import resource
import shutil
import struct
import subprocess
import sys
import tempfile
import time

def run(where, *args, data=None, extra=None):
    return subprocess.run(args, cwd=where, env=env | (extra or {}), input=data, text=True,
        capture_output=True, check=True).stdout.strip()

def fixture(sources, machines):
    case = lab / f"{sources}-{machines}"
    case.mkdir()
    work = case / "work"
    work.mkdir()
    origin = case / "origin.git"
    git = lambda *args, **kw: run(work, "git", *args, **kw)
    git("init", "-q", "-b", "main")
    (work / "file").write_text("seed")
    git("add", "file")
    git("commit", "-qm", "seed")
    git("clone", "-q", "--bare", ".", str(origin))
    # Receive-pack can leave detached maintenance racing the snapshot copy.
    run(origin, "git", "config", "receive.autogc", "false")
    git("remote", "add", "origin", str(origin))
    git("config", "gc.auto", "0")
    git("config", "maintenance.auto", "false")
    run(work, "aigit", "init", "--json")
    git("config", "aigit.multi.program", str(bin_dir / "aigit-multi"))
    (bin_dir / "aigit-multi").unlink(missing_ok=True)
    (bin_dir / "aigit-multi").symlink_to(programs["before"])
    run(work, "aigit", "multi", "install", "origin", "--no-drafts", "--json")
    run(work, "aigit", "multi", "stop", "--json")
    own = run(origin, "git", "for-each-ref", "refs/aigit/machines/", "--format=%(objectname)")
    template = json.loads(run(origin, "git", "show", f"{own}:manifest.json"))
    for index in range(sources):
        git("remote", "add", f"source{index}", str(case / f"source{index}.git"))
        git("config", "--add", "aigit-multi.also", f"source{index}")
        run(case, "git", "clone", "--bare", str(origin), f"source{index}.git")
        run(case / f"source{index}.git", "git", "config", "receive.autogc", "false")
    staging = case / "staging"
    run(case, "git", "clone", str(origin), str(staging))
    for phase in ("idle", "active"):
        if phase == "active":
            (staging / "file").write_text("updated trunk")
            run(staging, "git", "commit", "-qam", "new shared")
        new_main = run(staging, "git", "rev-parse", "HEAD")
        for index in range(machines):
            name = f"machine{index:08x}"
            record = template | {"machine": name, "name": name, "site": "fixture:" + name,
                "main": new_main, "synced_shared": new_main, "seq": template["seq"] + (phase == "active")}
            blob = run(staging, "git", "hash-object", "-w", "--stdin", data=json.dumps(record, sort_keys=True))
            tree = run(staging, "git", "mktree", data=f"100644 blob {blob}\tmanifest.json\n")
            oid = run(staging, "git", "commit-tree", tree, "-m", "sheet")
            run(staging, "git", "update-ref", f"refs/aigit/machines/{name}", oid)
        for index in range(sources):
            run(staging, "git", "push", "-q", str(case / f"source{index}.git"), "main",
                "+refs/aigit/machines/*:refs/aigit/machines/*")
        run(staging, "git", "push", "-q", "origin", "main",
            *[f"+refs/aigit/machines/machine{index:08x}" for index in range(machines // 2)])
        if phase == "idle":
            for _ in range(2):
                result = json.loads(run(work, "aigit", "multi", "run", "--once", "--json"))
            assert result["noop"] and result["active_machines"] == machines + 1, result
            shutil.copytree(work, case / "snapshot")
        for path in [origin, *(case / f"source{i}.git" for i in range(sources))]:
            shutil.copytree(path, case / (path.name + "." + phase))
    return case, new_main

def sample(case, layer, phase, instrument, sources, machines, new_main):
    work = case / "work"
    for path in [work, case / "origin.git", *(case / f"source{i}.git" for i in range(sources))]:
        shutil.rmtree(path)
        snap = case / ("snapshot" if path == work else path.name + "." + phase)
        shutil.copytree(snap, path)
    link = bin_dir / "aigit-multi"
    link.unlink()
    link.symlink_to(programs[layer])
    trace = case / "trace"
    packs = case / "packs"
    if instrument:
        for path in (trace, packs):
            if path.exists():
                shutil.rmtree(path)
            path.mkdir()
    start = time.perf_counter()
    prev = resource.getrusage(resource.RUSAGE_CHILDREN)
    result = json.loads(run(work, "aigit", "multi", "run", "--once", "--json",
        extra={"GIT_TRACE2_EVENT": str(trace), "PACKS": str(packs)} if instrument else None))
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = 1000 * (after.ru_utime + after.ru_stime - prev.ru_utime - prev.ru_stime)
    wall = 1000 * (time.perf_counter() - start)
    entry = {"sources": sources, "machines": machines, "phase": phase, "layer": layer,
             "cpu_ms": round(cpu, 3), "wall_ms": round(wall, 3)}
    if phase == "active":
        assert result["active_machines"] == machines + 1, result
        assert run(work, "git", "rev-parse", "refs/aigit/main") == new_main
        refs = run(work, "git", "for-each-ref", "refs/aigit/remote/origin/machines/machine*",
            "--format=%(objectname) %(refname)").splitlines()
        assert len(refs) == machines, refs
        for row in refs:
            oid, name = row.split()
            exact = run(case / "source0.git", "git", "rev-parse", "refs/aigit/machines/" + name.split("/")[-1])
            assert oid == exact, row
    else:
        assert result["noop"], result
    if instrument:
        commands = collections.Counter()
        fetch_args = []
        for file in trace.iterdir():
            for line in file.read_text().splitlines():
                event = json.loads(line)
                if event.get("event") == "cmd_name":
                    commands[event["name"]] += 1
                if event.get("event") == "start" and "fetch" in event.get("argv", []):
                    fetch_args.append(event["argv"])
        entry["commands"] = dict(sorted(commands.items()))
        entry["packs"] = []
        for f in packs.iterdir():
            data = f.read_bytes()
            if not data:
                continue
            assert data[:4] == b"PACK", f
            entry["packs"].append([struct.unpack_from(">I", data, 8)[0], len(data)])
        entry["packs"].sort()
        if phase == "active":
            assert entry["packs"], entry
            run(work, "git", "fsck", "--strict")
            assert fetch_args and all(("--refmap=" in args) == (layer == "after") for args in fetch_args), fetch_args
    print(json.dumps(entry), flush=True)

def main():
    global lab, bin_dir, env, programs
    if len(sys.argv) != 4:
        raise SystemExit("usage: multi_round_fetch.py AIGIT BEFORE_MULTI AFTER_MULTI")
    aigit, before, after = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    programs = {"before": before, "after": after}
    with tempfile.TemporaryDirectory(prefix="multi-round-fetch-") as tmp:
        lab = Path(tmp).resolve()
        git_bin = shlex.quote(shutil.which("git"))
        bin_dir = lab / "bin"
        bin_dir.mkdir(exist_ok=True)
        (bin_dir / "git").write_text('#!/bin/sh\ncase " $* " in *" fetch "*) if [ -n "$PACKS" ]; then export GIT_TRACE_PACKFILE="$PACKS/$$"; fi;; esac\nexec ' + git_bin + ' "$@"\n')
        (bin_dir / "git").chmod(0o755)
        (bin_dir / "aigit").symlink_to(aigit)
        env = os.environ.copy()
        env = {k: v for k, v in env.items() if not k.startswith(("GIT_", "AIGIT_", "CODEX_"))}
        env.update(PATH=str(bin_dir) + ":" + env["PATH"], GIT_CONFIG_GLOBAL="/dev/null",
            GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0", AIGIT_NO_RUNNER="1",
            AIGIT_INSTALL_ROOT=str(lab / "isolated-install"),
            GIT_AUTHOR_NAME="Bench", GIT_COMMITTER_NAME="Bench", GIT_AUTHOR_EMAIL="bench@local",
            GIT_COMMITTER_EMAIL="bench@local", GIT_AUTHOR_DATE="@1798824000 +0000",
            GIT_COMMITTER_DATE="@1798824000 +0000")
        for sources, machines in [(1, 4), (4, 24), (8, 96)]:
            case, new = fixture(sources, machines)
            for phase in ("idle", "active"):
                for trial in range(6):
                    layers = ["before", "after"] if trial % 2 == 0 else ["after", "before"]
                    for layer in layers:
                        sample(case, layer, phase, trial == 0, sources, machines, new)


if __name__ == "__main__":
    main()
