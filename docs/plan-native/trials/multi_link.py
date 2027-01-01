"""Replay the Lean cases both ways over one SSH connection.

Usage: multi_link.py PLAN -- ssh [options] HOST
The peer receives only this driver, the fixture library and the plan. All
refs belong to disposable bare repositories. The JSON envelope adds control
messages, so use this for correctness, not network performance.
"""
from base64 import b64decode, b64encode
import json
from pathlib import Path
import platform
import shlex
import hashlib
import shutil
import subprocess
import sys
import tempfile

from multi_subscription import ACK, BRANCH, WANT, Repo, Server, check, check_batch, environment


# aigit run passes stdout through but does not inherit stdin. Relay only this
# session's lines to the queued peer via a FIFO in its temporary directory.
BOOTSTRAP = r"""
import json, os, pathlib, subprocess, sys, tempfile, threading
incoming = os.fdopen(os.dup(0), "rb")
def relay():
    with open("requests", "wb") as pipe:
        for line in incoming:
            pipe.write(line)
            pipe.flush()

with tempfile.TemporaryDirectory(prefix="multi-link-") as tmp:
    os.chdir(tmp)
    driver, library, plan = json.loads(incoming.readline())
    pathlib.Path("multi_link.py").write_text(driver)
    pathlib.Path("multi_subscription.py").write_text(library)
    pathlib.Path("plan.json").write_text(plan)
    os.mkfifo("requests")
    threading.Thread(target=relay, daemon=True).start()
    search = os.path.expanduser("~/.local/aigit/bin:") + os.environ["PATH"]
    if directory := os.environ.get("MULTI_TRIAL_BIN"):
        binary = pathlib.Path(directory, "aigit-multi").resolve(strict=True)
        search = str(binary.parent) + os.pathsep + search
    env = dict(os.environ, PATH=search)
    subprocess.run(["aigit", "run", "--", "python3", "-Bu", "multi_link.py", "plan.json", "--peer"],
                   env=env, check=True)
"""


class Link:
    def __init__(self, reader, writer):
        self.reader, self.writer = reader, writer

    def send(self, msg):
        print(json.dumps(msg), file=self.writer, flush=True)

    def read(self):
        return json.loads(self.reader.readline())


def sender(link, root, batches):
    repo = Repo(root / "source", environment(root))
    commits = {}
    for n in range(10, batches[-1]["head"] + 1):
        commits[n] = repo.commit(n, commits.get(n - 1))
    repo.git("update-ref", BRANCH, commits[10])
    current = 10
    server = None
    try:
        for i, b in enumerate(batches):
            if b["connect"] and server:
                # Drop the previous subscription without forwarding its ACK.
                server.close()
                server = None
            request = link.read()
            check(request["base"], commits[b["base"]])
            # The client has read its ref, but the subscription request (or
            # held ACK) has not reached the real server yet.
            for n in range(current + 1, b["head"] + 1):
                repo.git("update-ref", BRANCH, commits[n], commits[n - 1])
            current = b["head"]
            if b["connect"]:
                server = Server(repo, root / f"trace-{i}")
                check(server.line(), dict(protocol=3, event="ready"))
            server.send(request["message"])
            frame, payload = server.batch()
            link.send(dict(frame=frame, data=b64encode(payload).decode(), tip=commits[current]))
        ack = link.read()
        check(ack, ACK)
        server.send(ack)
    finally:
        if server:
            server.close()
    link.send(commits)
    result = link.read()
    check(result["tip"], commits[current])
    return result


def receiver(link, root, batches):
    repo = Repo(root / "dest", environment(root))
    repo.git("update-ref", BRANCH, repo.commit(10, None))
    rows = []
    for b in batches:
        old = repo.git("rev-parse", BRANCH)
        message = dict(protocol=3, want=WANT, have={BRANCH: old}) if b["connect"] else ACK
        link.send(dict(base=old, message=message))
        reply = link.read()
        data = b64decode(reply["data"], validate=True)
        new = reply["tip"]
        check_batch(reply["frame"], data, old, new, b["objects"])
        if data and b["save"]:
            repo.git("index-pack", "--stdin", "--fix-thin", "--strict", data=data)
            repo.git("update-ref", BRANCH, new, old)
        check(repo.git("rev-parse", BRANCH), new if b["save"] else old)
        rows.append(dict(head=b["head"], pack=len(data),
                         objects=int.from_bytes(data[8:12], "big"), saved=b["save"]))
    link.send(ACK)
    commits = {int(n): oid for n, oid in link.read().items()}
    repo.verify(commits, batches[-1]["head"])
    result = dict(tip=repo.git("rev-parse", BRANCH), rows=rows)
    link.send(result)
    return result


def run(link, plan, peer):
    binary = Path(shutil.which("aigit-multi")).resolve(strict=True)
    local = dict(system=platform.system(), arch=platform.machine(),
                 binary=str(binary), sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                 git=subprocess.check_output(["git", "--version"], text=True).strip(),
                 multi=subprocess.check_output(["aigit-multi", "--version"], text=True).strip())
    link.send(local)
    remote = link.read()
    if not peer:
        builds = [{key: host.pop(key) for key in ("binary", "sha256")} for host in (local, remote)]
        print(json.dumps(dict(local=local, remote=remote, builds=builds)), flush=True)
    for reverse in (False, True):
        action = sender if reverse == peer else receiver
        for name, batches in plan.items():
            with tempfile.TemporaryDirectory(prefix="multi-link-repo-") as tmp:
                result = action(link, Path(tmp), batches)
            if not peer:
                direction = "in" if reverse else "out"
                print(json.dumps(dict(direction=direction, case=name, **result)), flush=True)
    link.send("done")
    check(link.read(), "done")


if __name__ == "__main__":
    content = Path(sys.argv[1]).read_text()
    if sys.argv[2:] == ["--peer"]:
        with open("requests") as reader:
            run(Link(reader, sys.stdout), json.loads(content), True)
    else:
        check(sys.argv[2], "--")
        command = sys.argv[3:] + ["python3 -Bu -c " + shlex.quote(BOOTSTRAP)]
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as ssh:
            link = Link(ssh.stdout, ssh.stdin)
            here = Path(__file__)
            link.send([here.read_text(), here.with_name("multi_subscription.py").read_text(), content])
            run(link, json.loads(content), False)
        check(ssh.returncode, 0)
