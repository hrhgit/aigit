#!/bin/sh
# Check Go files changed between main and the candidate.
export PATH="$PATH:$HOME/.local/bin:/usr/local/go/bin:/opt/homebrew/bin"
python=python3
command -v "$python" >/dev/null 2>&1 || python=python
exec "$python" -c '
import json
import os
import shutil
import subprocess
import sys


def main():
    request = json.load(sys.stdin)
    if request.get("kind") != "land":
        return
    candidate = request["candidate"]
    base = request["main"]
    changes = subprocess.check_output([
        "git", "diff", "--name-only", "-z", "--diff-filter=AMR", base, candidate, "--", "*.go",
    ])
    paths = [os.fsdecode(raw) for raw in changes.split(b"\0") if raw]
    if not paths:
        return
    gofmt = shutil.which("gofmt")
    if gofmt is None:
        # 127: the check did not run. The landing passes with an alarm.
        print("缺少 gofmt，见 docs/plugins/go.md", file=sys.stderr)
        sys.exit(127)
    bad = []
    for path in paths:
        source = subprocess.check_output(["git", "show", f"{candidate}:{path}"])
        formatted = subprocess.run([gofmt], input=source, capture_output=True)
        if formatted.returncode or formatted.stdout != source:
            bad.append(path)
    if bad:
        print(json.dumps({
            "decision": "deny",
            "reason": "这些文件没按 gofmt 格式化：" + "、".join(bad),
            "paths": bad,
        }))


main()
'
