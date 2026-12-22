#!/bin/sh
# Check Rust files changed between main and the candidate.
export PATH="$HOME/.cargo/bin:$PATH"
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
    rustfmt = shutil.which("rustfmt")
    if rustfmt is None:
        print(json.dumps({
            "decision": "deny",
            "reason": "找不到 rustfmt，无法检查格式",
            "infra": True,
        }))
        return
    candidate = request["candidate"]
    base = request["main"]
    changes = subprocess.check_output([
        "git", "diff", "--name-only", "-z", "--diff-filter=AMR", base, candidate, "--", "*.rs",
    ])
    bad = []
    for raw_path in changes.split(b"\0"):
        if not raw_path:
            continue
        path = os.fsdecode(raw_path)
        source = subprocess.check_output(["git", "show", f"{candidate}:{path}"])
        formatted = subprocess.run(
            [rustfmt, "--edition", "2024", "--emit", "stdout"],
            input=source,
            capture_output=True,
        )
        if formatted.returncode or formatted.stdout != source:
            bad.append(path)
    if bad:
        print(json.dumps({
            "decision": "deny",
            "reason": "这些文件没按 rustfmt 格式化：" + "、".join(bad),
            "paths": bad,
        }))


main()
'
