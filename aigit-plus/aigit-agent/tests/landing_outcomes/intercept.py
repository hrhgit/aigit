#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, time

real = os.environ.pop("REAL_AIGIT")
mode = os.environ["INTERRUPT"]
root = pathlib.Path(__file__).parent
args = sys.argv[1:]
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
        sys.stdout.buffer.write(result.stdout)
        sys.exit(result.returncode)
if args != ["request"]:
    os.execv(real, [real] + args)
raw = sys.stdin.buffer.read()
req = json.loads(raw)
def forward():
    return subprocess.run([real, "request"], input=raw, stdout=subprocess.PIPE)
if req["op"] != "enqueue":
    if req["op"] == "changes" and mode == "offline" and (root / "calls").exists():
        sys.exit("lookup offline")
    if req["op"] == "changes" and mode == "partial" and (root / "calls").exists():
        result = json.loads(forward().stdout)
        del result["changes"][0]["queue"]
        print(json.dumps(result))
        sys.exit()
    if (
        req["op"] == "changes"
        and mode in ("intervening_conflict_union", "intervening_cancel")
        and not (root / "injected").exists()
    ):
        (root / "injected").touch()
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
    answer = forward()
    sys.stdout.buffer.write(answer.stdout)
    sys.exit(answer.returncode)

state = json.loads(pathlib.Path(os.environ["DIR_STATE"]).read_bytes())
log = root / "calls"
first = not log.exists()
with log.open("a") as calls:
    print(json.dumps([req, state["landing"].get("pending")]), file=calls)
if mode in ("offline", "timeout", "partial") or (first and mode == "before"):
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
    reply = subprocess.run([real, "request"], input=json.dumps(cancel).encode(),
                           check=True, stdout=subprocess.PIPE)
    (root / "intervening").write_bytes(reply.stdout)
if mode == "refused":
    print(json.dumps({"ok":False, "error":"invalid", "message":"invalid request"}))
    sys.exit(1)
if mode in ("crash_before", "crash_after"):
    if mode == "crash_after":
        (root / "answer").write_bytes(forward().stdout)
    (root / "reached").touch()
    for _ in range(3000):
        if (root / "go").exists():
            sys.exit()
        time.sleep(0.01)
    sys.exit("test did not release barrier")
if mode == "closed":
    close = {"op":"close", "protocol":2, "change":req["change"]}
    subprocess.run([real, "request"], input=json.dumps(close).encode(), check=True, stdout=subprocess.PIPE)
    sys.exit("lost response")
if mode == "reattach":
    new_dir = json.loads((root / "other-dir").read_bytes())
    publish = {"op":"publish", "protocol":2, "change":req["change"],
               "commit":req["version"], "dir":new_dir}
    subprocess.run([real, "request"], input=json.dumps(publish).encode(), check=True, stdout=subprocess.PIPE)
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
if mode == "after_land":
    os.environ["AIGIT_FAILPOINT"] = "after_land"
answer = forward()
(root / "answer").write_bytes(answer.stdout)
if mode == "lost":
    sys.exit("lost response")
if mode == "wrong":
    result = json.loads(answer.stdout)
    result["version"] = "wrong"
    result["state"] = "rejected"
    print(json.dumps(result))
    sys.exit()
if mode in ("cancel", "replace"):
    entry = json.loads(answer.stdout)["entry"]
    if mode == "cancel":
        cmd = ["queue", "cancel", str(entry)]
    else:
        pathlib.Path("g.txt").write_text("replaced\n")
        cmd = ["land", "--no-wait"]
    result = subprocess.run([real, *cmd, "--json"], stdout=subprocess.PIPE)
    (root / "intervening").write_bytes(result.stdout)
    sys.exit("lost response")
sys.stdout.buffer.write(answer.stdout)
sys.exit(answer.returncode)
