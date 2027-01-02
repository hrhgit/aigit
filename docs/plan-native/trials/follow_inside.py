"""Compare two local aigit builds in disposable linked worktrees on macOS/Linux.

Pass paths to the old and new executables. No live repository or service is used.
"""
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


def environment(base, args):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("AIGIT_", "GIT_"))}
    env.pop("TZ", None)
    env.update(HOME=str(base), XDG_CONFIG_HOME=str(base / ".config"),
               AIGIT_NO_RUNNER="1", AIGIT_NO_SERVICE="1", GIT_ATTR_NOSYSTEM="1",
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=str(base / "config"))
    if args.no_lib:
        env["AIGIT_NO_LIB"] = "1"
    env.pop("EMAIL", None)
    config = "[init]\n defaultBranch=main\n[user]\n name=Tester\n"
    if not args.implicit:
        config += " email=test@example.invalid\n"
    if args.mixed or args.seed_dir:
        config += "[core]\n autocrlf=input\n"
    (base / "config").write_text(config)
    # Simulate ten per-process transport settings without contacting a remote.
    keys = []
    for host in ("https://one.invalid", "https://two.invalid"):
        for section, option, value in (
                ("credential", "helper", ""), ("credential", "helper", "store"),
                ("credential", "useHttpPath", "true"), ("http", "proactiveAuth", "none"),
                ("http", "followRedirects", "initial")):
            keys.append((f"{section}.{host}.{option}", value))
    env["GIT_CONFIG_COUNT"] = str(len(keys))
    for n, (name, value) in enumerate(keys):
        env[f"GIT_CONFIG_KEY_{n}"] = name
        env[f"GIT_CONFIG_VALUE_{n}"] = value
    return env


def cpu():
    children = resource.getrusage(resource.RUSAGE_CHILDREN)
    return children.ru_utime + children.ru_stime


def starts(trace):
    result = collections.Counter()
    commands = {"add", "read-tree", "update-index", "update-ref", "var"}
    for path in trace.iterdir():
        for line in path.read_text().splitlines():
            event = json.loads(line)
            if event["event"] == "start":
                result[next((arg for arg in event["argv"] if arg in commands), "other")] += 1
    return result


def compare(base, args, order, samples, warm):
    repo = base / "repo"
    if args.seed_dir:
        # An exported snapshot only. Do not inherit repository or service settings.
        if any((args.seed_dir / name).exists() for name in (".git", ".aigit/config")):
            raise ValueError("Use a git archive export with .aigit/config renamed")
        shutil.copytree(args.seed_dir, repo, symlinks=True)
    else:
        repo.mkdir()
    env = environment(base, args)

    def run(*cmd, cwd=repo):
        proc = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
        if proc.returncode:
            raise RuntimeError(cmd, proc.stdout, proc.stderr)
        return proc.stdout.strip()

    binary = args.old

    def aigit(*cmd):
        return run(binary, "--json", *cmd)

    run("git", "init", "-q")
    for i in range(args.files):
        (repo / f"f{i}").write_text("seed\n")
    if args.mixed:
        (repo / ".gitignore").write_text("/target\n.DS_Store\n*.swp\n")
        (repo / "sub").mkdir()
        (repo / "sub/file").write_text("seed\n")
    run("git", "add", "-A")
    run("git", "commit", "-qm", "seed")
    if args.seed_dir:
        print("tracked", len(run("git", "ls-files", "-z").split("\0")) - 1, flush=True)
    aigit("init")
    aigit("queue", "run")
    peers = [base / f"w{i}" for i in range(args.dirs)]
    for peer in peers:
        aigit("connect", peer)
        if args.mixed:
            (peer / "target").mkdir()
            (peer / "target/output").write_text("ignored\n")
            (peer / ".DS_Store").write_text("local\n")

    for i, label in enumerate(order):
        binary = getattr(args, label)
        files = ["f0"]
        if args.mixed:
            files.extend(["sub/file", f"add{i}", f"sub/new {i}"])
        for name in files:
            (repo / name).write_text(f"{i:04}\n")
        aigit("land", "-m", "advance")
        head = run("git", "rev-parse", "refs/aigit/main")
        tree = run("git", "rev-parse", "refs/aigit/main^{tree}")
        assert all(run("git", "rev-parse", "HEAD", cwd=p) != head for p in peers)
        trace = base / f"trace{i}"
        trace.mkdir()
        env["GIT_TRACE2_EVENT"] = str(trace)
        before = cpu()
        start = time.monotonic()
        aigit("queue", "run")
        elapsed = time.monotonic() - start
        cost = cpu() - before
        calls = starts(trace)
        idle = base / f"idle{i}"
        idle.mkdir()
        env["GIT_TRACE2_EVENT"] = str(idle)
        aigit("queue", "run")
        del env["GIT_TRACE2_EVENT"]
        empty = starts(idle)
        for peer in peers:
            assert run("git", "rev-parse", "HEAD", cwd=peer) == head
            assert all((peer / name).read_text() == f"{i:04}\n" for name in files)
            assert run("git", "write-tree", cwd=peer) == tree
            assert not run("git", "status", "--porcelain", cwd=peer)
            if args.mixed:
                assert (peer / "target/output").read_text() == "ignored\n"
                assert (peer / ".DS_Store").read_text() == "local\n"
        print(label, round(cost, 4), round(elapsed, 4), dict(calls), "idle", dict(empty), flush=True)
        if not args.no_lib:
            assert not empty
            if label == "new" or args.old_inside:
                assert calls == ({"var": 1} if args.implicit else {})
            else:
                updates = 2 if args.mixed or args.old_separate_refresh else 1
                assert calls == {"add": args.dirs, "read-tree": args.dirs,
                                 "update-index": updates * args.dirs, "update-ref": args.dirs}, calls
        if i >= warm:
            samples[label].append((cost, elapsed, sum(calls.values())))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old", type=Path)
    parser.add_argument("new", type=Path)
    parser.add_argument("--files", type=int, default=3000)
    parser.add_argument("--dirs", type=int, default=26)
    parser.add_argument("--seed-dir", type=Path, help="Start with an exported project before adding test files")
    parser.add_argument("--mixed", action="store_true", help="Modify two files and add two")
    parser.add_argument("--implicit", action="store_true", help="Let Git supply the email")
    parser.add_argument("--fresh", action="store_true", help="Recreate the peers each round")
    parser.add_argument("--no-lib", action="store_true")
    old = parser.add_mutually_exclusive_group()
    old.add_argument("--old-inside", action="store_true",
                     help="Both versions already run the ordinary checkout inside aigit")
    old.add_argument("--old-separate-refresh", action="store_true",
                        help="The old binary runs update-index and refresh separately even for one file")
    args = parser.parse_args()
    args.old, args.new = args.old.resolve(), args.new.resolve()
    print(args, shutil.which("git"), flush=True)
    samples = collections.defaultdict(list)
    pair = ["old", "new"]
    if args.fresh:
        for order in (pair, pair[::-1], pair):
            for binary in order:
                with tempfile.TemporaryDirectory() as tmp:
                    compare(Path(tmp), args, [binary], samples, 0)
    else:
        with tempfile.TemporaryDirectory() as tmp:
            compare(Path(tmp), args, pair + pair + pair[::-1] * 2 + pair, samples, 2)
    for label, rows in samples.items():
        print("median", label, "cpu, wall, starts", *(statistics.median(col) for col in zip(*rows)))


if __name__ == "__main__":
    main()
