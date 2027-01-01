"""Measure an actual Rust core regression test across a historical change.

Run from the repository with aigit run -- python3 -B ... . Uses a disposable
source tree and target, and never touches the checkout's build outputs.
"""
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import time
import resource

NEW = "c1c2fb5ee617396492b3c67bd65be2b8a640c013"
TEST = "git_write_tree::the_library_writes_the_tree_git_writes"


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


def update(root, revision, paths):
    for path in paths:
        entry = subprocess.run(["git", "show", revision + ":" + path], capture_output=True)
        destination = root / path
        if entry.returncode:
            destination.unlink(missing_ok=True)
            continue
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(entry.stdout)


def check(root, target):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("GIT_", "AIGIT_", "CARGO_TARGET_"))}
    env.update(CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE="true")
    command = ["cargo", "test", "--locked", "--offline", "-p", "aigit-core",
               "--test", "all", "--message-format=json", TEST, "--", "--exact", "--nocapture"]
    result = subprocess.run(command, cwd=root, env=env, text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(result.stderr[-4000:] + result.stdout[-2000:])
    artifacts = []
    output = []
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            output.append(line)
            continue
        if isinstance(message, dict) and message.get("reason") == "compiler-artifact":
            artifacts.append(message)
    summary = "\n".join(output)
    if "test " + TEST + " ... ok" not in summary or "1 passed" not in summary:
        raise RuntimeError("requested test did not run: " + summary[-1500:])
    local = [a for a in artifacts if a["package_id"].startswith("path+")]
    return dict(artifacts=len(artifacts), rebuilt=sum(not a["fresh"] for a in artifacts),
                local=len(local), local_rebuilt=sum(not a["fresh"] for a in local),
                test_executed=1)


def main():
    if not __debug__:
        raise RuntimeError("assertions required")
    old = git("rev-parse", NEW + "^").decode().strip()
    paths = git("diff", "--name-only", "--no-renames", old, NEW).decode().splitlines()
    with tempfile.TemporaryDirectory(prefix="aigit-rust-", dir="/tmp") as folder:
        root, target = Path(folder) / "source", Path(folder) / "target"
        root.mkdir()
        start = clock()
        extract(NEW, root)
        print(json.dumps(dict(stage="export", **elapsed(start))), flush=True)
        for name, revision in [("new_cold", NEW), ("old_update", old),
                               ("new_update", NEW), ("new_repeat", NEW)]:
            start = clock()
            if name in ("old_update", "new_update"):
                update(root, revision, paths)
            prep = elapsed(start)
            start = clock()
            counts = check(root, target)
            print(json.dumps(dict(stage=name, prepare=prep, run=elapsed(start), **counts)),
                  flush=True)


if __name__ == "__main__":
    main()
