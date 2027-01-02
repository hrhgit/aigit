"""Measure an actual Rust core regression test across a historical change.

Run from the repository with aigit run -- python3 -B ... [--compare].
Each runner owns its target. Only linked trees share the disposable warm store.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import resource
import subprocess
import tarfile
import tempfile
import time

from route_sources import read_pair, write_files

NEW = "c1c2fb5ee617396492b3c67bd65be2b8a640c013"
TEST = "git_write_tree::the_library_writes_the_tree_git_writes"
SUITE = "crates/aigit-core/tests/git_write_tree.rs"


def git(*args):
    return subprocess.check_output(["git", *args])


def clock():
    usage = [resource.getrusage(x) for x in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN)]
    return time.monotonic(), sum(u.ru_utime + u.ru_stime for u in usage)


def elapsed(start):
    end = clock()
    return dict(wall_s=round(end[0] - start[0], 3), cpu_s=round(end[1] - start[1], 3))


def extract(revision, root):
    archive = subprocess.Popen(["git", "archive", revision], stdout=subprocess.PIPE)
    try:
        with tarfile.open(fileobj=archive.stdout, mode="r|") as stream:
            stream.extractall(root, filter="data")
    finally:
        archive.stdout.close()
        if archive.wait():
            raise RuntimeError("git archive failed")


def git_files(revision, paths):
    present = set(git("ls-tree", "--name-only", revision, "--", *paths).decode().splitlines())
    return {path: git("show", revision + ":" + path) for path in present}


def environment():
    return {k: v for k, v in os.environ.items()
            if not k.startswith(("GIT_", "AIGIT_", "CARGO_TARGET_"))}


def rust_hits(store):
    # Cargo can replay earlier compiler output. Count changes to stored hit
    # counters on Rust source records only, excluding the separate link records.
    hits = {}
    for tag in store.glob("*/*/CACHEDIR.TAG"):
        count = json.loads(tag.read_text().splitlines()[1])["hits"]
        if count:
            hits[tag] = count
    return hits


def restored(store, before):
    units = []
    for tag, count in rust_hits(store).items():
        increase = count - before.get(tag, 0)
        if increase:
            record = json.loads(tag.with_name("record.json").read_bytes())
            name = Path(record["depfile"].split(": ", 1)[0]).stem
            units.extend([name] * increase)
    return dict(rust_hits=len(units), core_hits=sum(u.startswith("aigit_core-") for u in units),
                test_hits=sum(u.startswith("all-") for u in units))


def verify(result, expected):
    artifacts = []
    output = []
    errors = []
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            output.append(line)
            continue
        if isinstance(message, dict) and message.get("reason") == "compiler-artifact":
            artifacts.append(message)
        if isinstance(message, dict) and message.get("reason") == "compiler-message":
            diagnostic = message["message"]
            if diagnostic["level"] == "error" and diagnostic["code"]:
                errors.append(diagnostic["code"]["code"])
    local = [a for a in artifacts if a["package_id"].startswith("path+")]
    programs = [a["executable"] for a in local if a["target"]["name"] == "all" and a["executable"]]
    tests = [line for line in output if line.startswith("test " + TEST + " ... ")]
    expected_tests = [] if expected == "E0599" else ["test " + TEST + " ... " + expected]
    expected_codes = {"E0599"} if expected == "E0599" else set()
    if (result.returncode != (0 if expected == "ok" else 101) or tests != expected_tests
            or set(errors) != expected_codes or len(programs) != len(expected_tests)):
        raise RuntimeError((expected, errors, tests, result.stderr[-4000:], result.stdout[-2000:]))
    counts = dict(artifacts=len(artifacts), rebuilt=sum(not a["fresh"] for a in artifacts),
                  local=len(local), local_rebuilt=sum(not a["fresh"] for a in local),
                  outcome=expected, test_executed=len(tests))
    if programs:
        with open(programs[0], "rb") as binary:
            counts["program_sha256"] = hashlib.file_digest(binary, "sha256").hexdigest()
    return counts


def diagnose(program, tree, output, paths):
    # Probe a dependency, a downstream package, a shared input and an unowned file.
    expected = dict.fromkeys(paths, False)
    expected.update({"crates/aigit-store/src/lib.rs": False, "crates/aigit/src/main.rs": True,
                     "Cargo.lock": None, "README.md": None})
    start = clock()
    data = subprocess.check_output([program, *expected], cwd=tree, env=environment(),
                                   input=output, text=True)
    cost = elapsed(start)
    disjoint = json.loads(data)
    if disjoint != expected:
        raise RuntimeError((expected, disjoint))
    return dict(disjoint=disjoint, diagnosis=cost)


def check(root, target, store, expected, diagnostics, paths):
    env = dict(environment(), CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE="true")
    command = ["cargo", "test", "--locked", "--offline", "-p", "aigit-core",
               "--test", "all", "--message-format=json", TEST, "--", "--exact", "--nocapture"]
    if store is not None:
        before = rust_hits(store)
        command = ["sh", ".aigit/warm", *command]
    start = clock()
    result = subprocess.run(command, cwd=root, env=env, text=True, capture_output=True)
    run = elapsed(start)
    counts = verify(result, expected)
    if diagnostics and expected == "E0599":
        counts.update(diagnose(diagnostics, root, result.stdout, paths))
    hits = restored(store, before) if store is not None else {}
    return dict(run=run, **counts, **hits)


def compare_trees(root, other):
    # Only Git's common directory is needed. Both source snapshots come from NEW.
    env = environment()
    subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
    subprocess.run(["git", "worktree", "add", "-q", "--orphan", "-b", "second", str(other)],
                   cwd=root, env=env, check=True)
    return root / ".git/aigit-build-cache/v1/rust"


def stages(root, other, old, paths, compare, revisions):
    def update(tree, revision, selected):
        files = git_files(revision, selected) if revisions is None else revisions[revision]
        write_files(tree, files, selected)

    yield "new_cold", root, "ok"
    update(root, old, paths)
    yield "old_update", root, "ok"
    update(root, NEW, paths)
    yield "new_update", root, "ok"
    yield "new_repeat", root, "ok"
    if not compare:
        return
    update(root, old, paths)
    yield "old_again", root, "ok"
    update(root, NEW, paths)
    yield "new_again", root, "ok"
    extract(NEW, other)
    yield "other_tree", other, "ok"

    # Keep the new tests but withhold the implementation they call. Both
    # versions have passing test binaries in the store by this point.
    update(other, old, [path for path in paths if path != SUITE])
    yield "missing_api", other, "E0599"
    update(other, NEW, paths)
    case = other / SUITE
    good = b'assert_eq!(gits, 0, "written inside");'
    original = case.read_bytes()
    if original.count(good) != 1:
        raise RuntimeError("expected exactly one assertion to change")
    case.write_bytes(original.replace(good, good.replace(b"0", b"1")))
    yield "bad_assertion", other, "FAILED"
    case.write_bytes(original)
    yield "repaired", other, "ok"


def replay(old, paths, compare, trial, sources, diagnostics):
    with tempfile.TemporaryDirectory(prefix="aigit-rust-", dir="/tmp") as folder:
        base = Path(folder).resolve()
        root, other = base / "source", base / "other"
        root.mkdir()
        start = clock()
        extract(NEW, root)
        print(json.dumps(dict(trial=trial, stage="export", **elapsed(start))), flush=True)
        revisions = None
        if sources:
            start = clock()
            before, after = read_pair(sources, NEW, paths, paths)
            revisions = {old: before, NEW: after}
            print(json.dumps(dict(trial=trial, stage="read_pair", **elapsed(start))), flush=True)

        runs = [("cargo", None)]
        if compare:
            runs.append(("warm", compare_trees(root, other)))
        if trial == 2:
            runs.reverse()
        start = clock()
        for name, tree, expected in stages(root, other, old, paths, compare, revisions):
            prep = elapsed(start)
            for runner, store in runs:
                counts = check(tree, tree / ("target-" + runner), store, expected, diagnostics, paths)
                row = dict(trial=trial, stage=name, runner=runner, prepare=prep, **counts)
                print(json.dumps(row), flush=True)
            runs.reverse()
            start = clock()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compare", action="store_true", help="also run the repository's build cache")
    parser.add_argument("--sources", type=Path, help="read both revisions once with route_sources")
    parser.add_argument("--diagnose", type=Path, help="check failed packages with route_diagnose in --compare")
    args = parser.parse_args()
    if args.diagnose and not args.compare:
        parser.error("--diagnose requires --compare")
    diagnostics = args.diagnose.resolve() if args.diagnose else None
    old = git("rev-parse", NEW + "^").decode().strip()
    paths = git("diff", "--name-only", "--no-renames", old, NEW).decode().splitlines()
    replay(old, paths, args.compare, 1, args.sources, diagnostics)
    if args.compare:
        replay(old, paths, True, 2, args.sources, diagnostics)


if __name__ == "__main__":
    main()
