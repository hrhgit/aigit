#!/usr/bin/env python3
"""Rust 和 Go 自动请求流共用的测试进程。"""
import json
import os
from pathlib import Path
import sys

assert sys.argv[1:] == ["request", "--stream"]
root = Path(__file__).parent
with (root / "calls").open("a", buffering=1) as log:
    for line in sys.stdin:
        req = json.loads(line)
        assert req["protocol"] == 2
        op = req["op"]
        print(op, file=log)
        if op == "merge" and not (root / "once").exists():
            (root / "once").touch()
            sys.exit(1)
        if op in ("publish", "close", "enqueue") or (op == "advance" and "commit" in req):
            sys.stdout.write('{"ok":')
            sys.exit(1)
        if op == "advance":
            reply = dict(ok=False, error="changed", message="moved", data=dict(pid=os.getpid()))
        else:
            reply = dict(ok=True, pid=os.getpid(), agent=os.environ["AIGIT_AGENT"])
        print(json.dumps(reply), flush=True)
    print("eof", file=log)
