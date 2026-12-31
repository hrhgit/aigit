#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys

real = os.environ.pop("REAL_AIGIT")
mode = os.environ["INTERRUPT"]
root = pathlib.Path(__file__).parent
args = sys.argv[1:]
stream = args == ["request", "--stream"]


def injected():
    (root / "fault").write_text(mode)


if args[:2] == ["queue", "wait"]:
    (root / "wait").touch()
    if mode in ("publish_after_wait", "replace_before_wait"):
        if mode == "replace_before_wait":
            pathlib.Path("g.txt").write_text("replaced\n")
            subprocess.run([real, "land", "--no-wait", "--json"], check=True, stdout=subprocess.PIPE)
        result = subprocess.run([real, *args], stdout=subprocess.PIPE)
        if mode == "publish_after_wait":
            pathlib.Path("g.txt").write_text("newer\n")
            subprocess.run([real, "publish", "--json"], check=True, stdout=subprocess.PIPE)
        injected()
        sys.stdout.buffer.write(result.stdout)
        sys.exit(result.returncode)
if not stream and args != ["request"]:
    os.execv(real, [real] + args)


def forward(raw, **env):
    return subprocess.run([real, *args], input=raw, stdout=subprocess.PIPE,
                          env={**os.environ, **env})


def reply(answer):
    if not answer.stdout:
        sys.exit(answer.returncode)
    sys.stdout.buffer.write(answer.stdout)
    sys.stdout.buffer.flush()
    if not stream:
        sys.exit(answer.returncode)


def inject_intervening():
    spec = json.loads((root / "inject.json").read_bytes())
    if mode == "intervening_conflict_union":
        subprocess.run(
            [real, "-C", spec["peer_dir"], "land", "--no-wait", "--json"],
            check=True,
            stdout=subprocess.PIPE,
            env={**os.environ, "AIGIT_NO_RUNNER": "1"},
        )
        enq = {
            "protocol": 2,
            "op": "enqueue",
            "change": spec["change"],
            "version": spec["version"],
        }
        out = subprocess.run(
            [real, "-C", spec["repo"], "request"],
            input=json.dumps(enq).encode(),
            check=True,
            stdout=subprocess.PIPE,
            env={**os.environ, "AIGIT_NO_RUNNER": "1"},
        )
        (root / "intervening").write_bytes(out.stdout)
        pathlib.Path(spec["attrs"]).write_text("f.txt merge=union\n")
    else:
        enq = {
            "protocol": 2,
            "op": "enqueue",
            "change": spec["change"],
            "version": spec["version"],
        }
        out = subprocess.run(
            [real, "-C", spec["repo"], "request"],
            input=json.dumps(enq).encode(),
            check=True,
            stdout=subprocess.PIPE,
            env={**os.environ, "AIGIT_NO_RUNNER": "1"},
        )
        entry = json.loads(out.stdout)["entry"]
        cancel = {"protocol": 2, "op": "cancel", "entry": entry}
        rep = subprocess.run(
            [real, "-C", spec["repo"], "request"],
            input=json.dumps(cancel).encode(),
            check=True,
            stdout=subprocess.PIPE,
            env={**os.environ, "AIGIT_NO_RUNNER": "1"},
        )
        (root / "intervening").write_bytes(rep.stdout)

    injected()


def handle(raw):
    req = json.loads(raw)
    if req["op"] != "enqueue":
        if req["op"] == "changes" and mode == "offline" and (root / "calls").exists():
            injected()
            sys.exit("lookup offline")
        if req["op"] == "changes" and mode == "partial" and (root / "calls").exists():
            result = json.loads(forward(raw).stdout)
            del result["changes"][0]["queue"]
            injected()
            print(json.dumps(result), flush=True)
            return
        if (
            req["op"] == "changes"
            and mode in ("intervening_conflict_union", "intervening_cancel")
            and not (root / "fault").exists()
        ):
            inject_intervening()
        return reply(forward(raw))
    enqueue(raw, req)


def enqueue(raw, req):
    if mode in ("intervening_conflict_union", "intervening_cancel") and not (root / "fault").exists():
        inject_intervening()

    state = json.loads(pathlib.Path(os.environ["DIR_STATE"]).read_bytes())
    log = root / "calls"
    first = not log.exists()
    with log.open("a") as calls:
        print(json.dumps([req, state["landing"].get("pending")]), file=calls)
    if mode in ("offline", "timeout", "partial") or (first and mode == "before"):
        if mode in ("before", "timeout"):
            injected()
        sys.exit("enqueue timeout")
    if mode == "cancel_in_gap":
        if first:
            sys.exit("request was not delivered")
        # Between the final check and a retry, someone else submits then
        # cancels this exact version. The retry must not undo their decision.
        other = {k:v for k,v in req.items() if k != "expect"}
        answer = subprocess.run([real, "request"], input=json.dumps(other).encode(),
                                check=True, stdout=subprocess.PIPE)
        entry = json.loads(answer.stdout)["entry"]
        cancel = {"protocol":2, "op":"cancel", "entry":entry}
        canceled = subprocess.run([real, "request"], input=json.dumps(cancel).encode(),
                                  check=True, stdout=subprocess.PIPE)
        (root / "intervening").write_bytes(canceled.stdout)
        injected()
    if mode == "refused":
        injected()
        print(json.dumps({"ok":False, "error":"invalid", "message":"invalid request"}), flush=True)
        if not stream:
            sys.exit(1)
        return
    if mode in ("crash_before", "crash_after"):
        if mode == "crash_after":
            (root / "answer").write_bytes(forward(raw).stdout)
        parent = os.getppid()
        if parent > 1:
            injected()
            os.kill(parent, 9)
        sys.exit()
    if mode == "closed":
        close = {"op":"close", "protocol":2, "change":req["change"]}
        subprocess.run([real, "request"], input=json.dumps(close).encode(), check=True, stdout=subprocess.PIPE)
        injected()
        sys.exit("lost response")
    if mode == "reattach":
        new_dir = json.loads((root / "other-dir").read_bytes())
        publish = {"op":"publish", "protocol":2, "change":req["change"],
                   "commit":req["version"], "dir":new_dir}
        subprocess.run([real, "request"], input=json.dumps(publish).encode(), check=True, stdout=subprocess.PIPE)
        injected()
        sys.exit("lost response")
    if mode in ("external", "noop"):
        def git(*args):
            return subprocess.check_output(["git", *args], text=True).strip()
        main = git("rev-parse", "refs/aigit/main")
        tree = git("rev-parse", req["version"] + "^{tree}")
        msg = "same content" if mode == "noop" else (
            "external\n\nAigit-Change: {change}\nAigit-Version: {version}\n".format(**req))
        commit = git("commit-tree", tree, "-p", main, "-m", msg)
        git("update-ref", "refs/aigit/main", commit, main)
        injected()
    if mode == "after_land":
        answer = forward(raw, AIGIT_FAILPOINT="after_land")
        if answer.returncode and not answer.stdout:
            injected()
    else:
        answer = forward(raw)
    (root / "answer").write_bytes(answer.stdout)
    if mode == "lost":
        injected()
        sys.exit("lost response")
    if mode == "wrong":
        result = json.loads(answer.stdout)
        result["version"] = "wrong"
        result["state"] = "rejected"
        injected()
        print(json.dumps(result), flush=True)
        return
    if mode in ("cancel", "replace"):
        entry = json.loads(answer.stdout)["entry"]
        if mode == "cancel":
            cmd = ["queue", "cancel", str(entry)]
        else:
            pathlib.Path("g.txt").write_text("replaced\n")
            cmd = ["land", "--no-wait"]
        result = subprocess.run([real, *cmd, "--json"], stdout=subprocess.PIPE)
        (root / "intervening").write_bytes(result.stdout)
        injected()
        sys.exit("lost response")
    reply(answer)


if stream:
    for line in sys.stdin.buffer:
        handle(line)
else:
    handle(sys.stdin.buffer.read())
