#!/bin/sh
# Check that the merged candidate compiles. Keep Cargo and Git checkout state in the center.
export PATH="$HOME/.cargo/bin:$PATH"
python=python3
command -v "$python" >/dev/null 2>&1 || python=python
exec "$python" -c '
import datetime
import errno
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time


def answer(decision, reason="", *, infra=False, paths=()):
    reply = {"decision": decision, "about": "candidate"}
    if reason:
        reply["reason"] = reason
    if infra:
        reply["infra"] = True
    if paths:
        reply["paths"] = sorted(set(paths))
    print(json.dumps(reply))


def lock_checkout(file):
    if os.name == "nt":
        import msvcrt
        # LK_LOCK waits ten seconds per call. A concurrent Cargo check can take longer.
        while True:
            try:
                msvcrt.locking(file.fileno(), msvcrt.LK_LOCK, 1)
                return
            except OSError as error:
                if error.errno not in (errno.EACCES, errno.EDEADLK):
                    raise
    else:
        import fcntl
        fcntl.flock(file, fcntl.LOCK_EX)


def diagnostics(log):
    messages, paths = [], set()
    for line in log.open(encoding="utf-8", errors="replace"):
        try:
            item = json.loads(line)
        except ValueError:
            messages.append(line.rstrip())
            continue
        if item.get("reason") != "compiler-message":
            continue
        message = item["message"]
        if message["level"] == "error":
            messages.append(message["message"])
            paths.update(span["file_name"] for span in message["spans"] if span["is_primary"])
    return "\n".join(messages[-20:])[-3000:], paths


def check(root, candidate, cargo):
    work = root / "work"
    work.mkdir(exist_ok=True)
    log = root / "last.log"
    env = os.environ.copy()
    env.pop("GIT_WORK_TREE", None)
    env.pop("GIT_INDEX_FILE", None)
    checkout_env = dict(env, GIT_WORK_TREE=str(work), GIT_INDEX_FILE=str(root / "index"))
    with log.open("wb") as output:
        checkout = subprocess.run(
            ["git", "read-tree", "--reset", "-u", candidate],
            env=checkout_env, stdout=output, stderr=subprocess.STDOUT,
        )
        if checkout.returncode:
            answer("deny", f"检出候选 {candidate} 失败", infra=True)
            return
        env.pop("GIT_DIR", None)
        env["CARGO_TARGET_DIR"] = str(root / "target")
        start = time.monotonic()
        try:
            result = subprocess.run(
                [cargo, "check", "--workspace", "--all-targets", "--quiet", "--message-format=json"],
                cwd=work, env=env, stdout=output, stderr=subprocess.STDOUT, timeout=900,
            )
        except subprocess.TimeoutExpired:
            answer("deny", "编译检查超过 15 分钟没跑完", infra=True)
            return
    status = "pass" if result.returncode == 0 else f"fail({result.returncode})"
    with (root / "history.log").open("a", encoding="utf-8") as history:
        stamp = datetime.datetime.now().astimezone().isoformat(timespec="seconds")
        print(f"{stamp} {status} {candidate} {int(time.monotonic() - start)}s", file=history)
    if result.returncode == 0:
        answer("allow")
    else:
        text, paths = diagnostics(log)
        reason = "合并候选编译不过（cargo check --workspace --all-targets）"
        answer("deny", f"{reason}\n{text}", paths=paths)


def main():
    request = json.load(sys.stdin)
    if request.get("kind") != "land":
        return
    candidate = request.get("candidate")
    if not candidate:
        answer("deny", "落地请求缺少 candidate，无法检查编译", infra=True)
        return
    cargo = shutil.which("cargo")
    if cargo is None:
        answer("deny", "找不到 cargo，无法检查编译", infra=True)
        return
    root = Path(os.environ["AIGIT_DIR"]) / "precheck"
    root.mkdir(exist_ok=True)
    with (root / "lock").open("a+b") as lock:
        lock_checkout(lock)
        check(root, candidate, cargo)


main()
'
