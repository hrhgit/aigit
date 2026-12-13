#!/usr/bin/env python3
"""Self-tests for `smoke.py` using a temporary mock v1 bin-dir.

Verifies:
  1. Missing binaries in `--bin-dir` exit 2 with a clear diagnostic.
  2. Unintegrated binaries (without `host setup`) fail cleanly with exit 1.
  3. Full v1 protocol (`aigit`, `aigit-setup`, `aigit-agent`) passes `smoke.py`
     end-to-end against the real `aigit-agent-demo` executable.
"""

import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

DIR = Path(__file__).resolve().parent
ADAPTER = DIR / "aigit-agent-demo"
SMOKE = DIR / "smoke.py"

FAKE_AIGIT = r'''#!/usr/bin/env python3
import os, subprocess, sys
from pathlib import Path

bin_dir = Path(__file__).resolve().parent
args = sys.argv[1:]
cwd = os.getcwd()
if len(args) >= 2 and args[0] == "-C":
    cwd = args[1]
    args = args[2:]

if not args:
    sys.exit(2)
cmd, rest = args[0], args[1:]
if cmd == "connect":
    target = rest[0]
    wt = target if os.path.isabs(target) else os.path.normpath(os.path.join(cwd, target))
    branch = "aigit/" + os.path.basename(wt)
    subprocess.run(["git", "worktree", "add", "-q", "-b", branch, wt], cwd=cwd, check=True)
    # Simulate the dir_connected subscription on the mock installer.
    subprocess.run([str(bin_dir / "aigit-setup")], cwd=cwd, check=True, stdout=subprocess.DEVNULL)
    sys.exit(0)
if cmd == "setup":
    sys.exit(subprocess.run([str(bin_dir / "aigit-setup"), *rest], cwd=cwd).returncode)
if cmd == "agent":
    sys.exit(subprocess.run([str(bin_dir / "aigit-agent"), *rest], cwd=cwd).returncode)
if cmd == "hold":
    sys.exit(subprocess.run([str(bin_dir / "aigit-agent"), "__mock_hold", *rest], cwd=cwd).returncode)
sys.stderr.write(f"fake aigit: unsupported {args}\n")
sys.exit(2)
'''

FAKE_SETUP = r'''#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

bin_dir = Path(__file__).resolve().parent
args = sys.argv[1:]
dry_run = "--dry-run" in args
check_mode = "--check" in args
remove_mode = "--remove" in args
cwd = os.getcwd()

common = subprocess.check_output(["git", "rev-parse", "--git-common-dir"], cwd=cwd, text=True).strip()
common_path = Path(common) if os.path.isabs(common) else (Path(cwd) / common).resolve()
state_file = common_path / "aigit-mock-setup.json"

wts = []
for ln in subprocess.check_output(["git", "worktree", "list", "--porcelain"], cwd=cwd, text=True).splitlines():
    if ln.startswith("worktree "):
        wts.append(ln[9:].strip())

if remove_mode:
    op = "remove_plan" if dry_run else "remove"
elif check_mode:
    op = "check"
elif dry_run:
    op = "plan"
else:
    op = "install"

req = {"version": 1, "op": op, "scope": "project", "dirs": wts, "hosts": [args[args.index("--host")+1]] if "--host" in args else []}
proc = subprocess.run(
    [str(bin_dir / "aigit-agent"), "host", "setup"],
    cwd=cwd, input=json.dumps(req), capture_output=True, text=True,
)
if proc.returncode != 0:
    print(json.dumps({"ok": False, "message": proc.stderr.strip() or proc.stdout.strip()}))
    sys.exit(1)
resp = json.loads(proc.stdout)
changed = any(i.get("changed") for h in resp.get("hosts", []) for i in h.get("items", []))
if op == "install":
    if not state_file.exists():
        state_file.write_text(json.dumps({"installed": True}), encoding="utf-8")
        changed = True
elif op == "remove" and "--host" not in args:
    if state_file.exists():
        state_file.unlink()
        changed = True
all_installed = all(i.get("installed") for h in resp.get("hosts", []) for i in h.get("items", []))
ok = bool(resp.get("ok")) and (all_installed if check_mode else True)
print(json.dumps({"ok": ok, "changed": changed, "hosts": resp.get("hosts", [])}, ensure_ascii=False))
sys.exit(0 if ok else 1)
'''

FAKE_AGENT = r'''#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

def common_dir(cwd: str) -> Path:
    out = subprocess.check_output(["git", "rev-parse", "--git-common-dir"], cwd=cwd, text=True).strip()
    p = Path(out)
    return p if p.is_absolute() else (Path(cwd) / p).resolve()

def state_path(cwd: str) -> Path:
    return common_dir(cwd) / "aigit-mock-agent.json"

def load_state(cwd: str) -> dict:
    p = state_path(cwd)
    return json.loads(p.read_text(encoding="utf-8")) if p.is_file() else {"dirs": {}}

def save_state(cwd: str, st: dict) -> None:
    state_path(cwd).write_text(json.dumps(st, ensure_ascii=False), encoding="utf-8")

def registered_hosts(cwd: str) -> dict[str, str]:
    res = subprocess.run(
        ["git", "config", "--local", "--get-regexp", r"^aigit-agent\.host\.[^.]+\.path$"],
        cwd=cwd, capture_output=True, text=True,
    )
    out = {}
    if res.returncode == 0:
        for line in res.stdout.splitlines():
            k, _, v = line.partition(" ")
            hid = k.split(".")[2]
            out[hid] = v.strip()
    return out

def call_adapter_setup(hid: str, prog: str, op: str, scope: str, dirs: list[str], cwd: str) -> dict:
    req = {"version": 1, "id": hid, "op": op, "scope": scope, "dirs": dirs, "program": prog}
    p = subprocess.run([prog, "setup"], cwd=cwd, input=json.dumps(req), capture_output=True, text=True)
    data = json.loads(p.stdout) if p.stdout.strip() else {"ok": False, "message": p.stderr.strip()}
    if p.returncode != 0 or not data.get("ok"):
        return {"id": hid, "ok": False, "message": data.get("message", "adapter failed"), "items": []}
    return {"id": hid, "ok": True, "message": data.get("message", ""), "items": data.get("items", [])}

def handle_host_setup(cwd: str) -> int:
    req = json.loads(sys.stdin.read())
    reg = registered_hosts(cwd)
    wanted = req.get("hosts") or sorted(reg.keys())
    op, scope, dirs = req["op"], req["scope"], req["dirs"]
    hosts_out, all_ok = [], True
    for hid in wanted:
        prog = reg.get(hid)
        if not prog or not os.path.isfile(prog):
            hosts_out.append({"id": hid, "ok": False, "message": f"missing program for {hid}", "items": []})
            all_ok = False
            continue
        if op in ("install", "remove"):
            pre = call_adapter_setup(hid, prog, "plan" if op == "install" else "remove_plan", scope, dirs, cwd)
            if not pre["ok"]:
                hosts_out.append(pre)
                all_ok = False
                continue
        res = call_adapter_setup(hid, prog, op, scope, dirs, cwd)
        if not res["ok"]:
            all_ok = False
        hosts_out.append(res)
    sys.stdout.write(json.dumps({"version": 1, "ok": all_ok, "hosts": hosts_out}, ensure_ascii=False) + "\n")
    sys.stdout.flush()
    return 0 if all_ok else 1

def handle_host_hook(cwd: str, hid: str, prog: str) -> int:
    reg = registered_hosts(cwd)
    if reg.get(hid) != prog:
        sys.stdout.write(json.dumps({"version": 1, "ok": False, "message": "program mismatch"}) + "\n")
        sys.stdout.flush()
        return 1
    req = json.loads(sys.stdin.readline())
    assert req.get("version") == 1 and req["event"]["host"] == hid and req["event"]["raw"] is None
    st = load_state(cwd)
    key = os.path.realpath(cwd)
    d = st["dirs"].setdefault(key, {"dir": cwd, "host": hid, "session": None, "idle": None, "wake_to": None, "held": [], "holds": [], "wrote": []})
    d.setdefault("holds", [])
    d.setdefault("wrote", [])
    ev, replies = req["event"], req.get("replies", {})
    if ev.get("session"):
        d["session"] = ev["session"]
    ww = req.get("wake_witness", {})
    if ww.get("kind") == "address" and ww.get("address"):
        d["wake_to"] = ww["address"]
    moment = ev["moment"]
    d["idle"] = None
    reply, ack, deliver_idx = {"kind": "nothing"}, False, []

    if moment == "before_tool":
        tool = ev.get("tool") or {}
        if tool.get("background") is not False or req.get("foreground_hold") is True:
            cid = tool.get("id") or "default"
            if not any(h["key"] == cid for h in d["holds"]):
                d["holds"].append({"key": cid, "left": 600, "until": 9999999999})
    elif moment == "after_tool":
        tool = ev.get("tool") or {}
        cid = tool.get("id")
        if cid:
            d["holds"] = [h for h in d["holds"] if h["key"] != cid]
        writes = tool.get("writes") or []
        for p in writes:
            if p not in d["wrote"]:
                d["wrote"].append(p)
        for idx, n in enumerate(d["held"]):
            if not n["todo"] and any(p in writes for p in n["paths"]):
                n["due"] = True
        if replies.get("context"):
            texts = [n["text"] for idx, n in enumerate(d["held"]) if n.get("due")]
            deliver_idx = [idx for idx, n in enumerate(d["held"]) if n.get("due")]
            if texts:
                reply = {"kind": "context", "text": "\n".join(texts)}
    elif moment == "before_model" and replies.get("context"):
        texts = [n["text"] for n in d["held"] if n.get("due")]
        deliver_idx = [idx for idx, n in enumerate(d["held"]) if n.get("due")]
        if texts:
            reply = {"kind": "context", "text": "\n".join(texts)}
    elif moment == "turn_end":
        todos = [(idx, n) for idx, n in enumerate(d["held"]) if n["todo"]]
        if todos and replies.get("continue"):
            reply = {"kind": "continue", "reason": "\n".join(n["text"] for _, n in todos)}
            deliver_idx = [idx for idx, _ in todos]
            ack = True
        elif not todos and (ev.get("turn_end") or {}).get("outcome") == "normal":
            d["idle"] = 1

    if not ack and deliver_idx:
        d["held"] = [n for idx, n in enumerate(d["held"]) if idx not in deliver_idx]
    save_state(cwd, st)
    sys.stdout.write(json.dumps({"version": 1, "ok": True, "reply": reply, "ack": ack}, ensure_ascii=False) + "\n")
    sys.stdout.flush()

    if ack:
        line2 = sys.stdin.readline()
        confirmed = False
        if line2:
            msg2 = json.loads(line2)
            confirmed = msg2.get("version") == 1 and msg2.get("written") is True
        if confirmed:
            d["held"] = [n for idx, n in enumerate(d["held"]) if idx not in deliver_idx]
            save_state(cwd, st)
            sys.stdout.write(json.dumps({"version": 1, "ok": True, "confirmed": True}) + "\n")
            sys.stdout.flush()
    return 0

def handle_tell(cwd: str, args: list[str]) -> int:
    key, text, todo, paths = "", "", False, []
    it = iter(args)
    for a in it:
        if a == "--key": key = next(it)
        elif a == "--text": text = next(it)
        elif a == "--todo": todo = True
        elif a == "--path": paths.append(next(it))
    st = load_state(cwd)
    d = st["dirs"].setdefault(os.path.realpath(cwd), {"dir": cwd, "host": None, "session": None, "idle": None, "wake_to": None, "held": []})
    d["held"].append({"key": key, "todo": todo, "paths": paths, "text": text, "due": False})
    save_state(cwd, st)
    if todo and d.get("idle") is not None and d.get("host") and d.get("session"):
        prog = registered_hosts(cwd).get(d["host"])
        if prog:
            wreq = {"version": 1, "id": d["host"], "session": d["session"], "dir": cwd, "address": d.get("wake_to"), "text": text}
            wp = subprocess.run([prog, "wake"], cwd=cwd, input=json.dumps(wreq), capture_output=True, text=True)
            if wp.returncode == 0 and json.loads(wp.stdout).get("outcome") == "delivered":
                d["held"] = [n for n in d["held"] if n["key"] != key]
                d["idle"] = None
                save_state(cwd, st)
    print(json.dumps({"ok": True, "key": key}))
    return 0

def handle_status(cwd: str) -> int:
    st = load_state(cwd)
    installed = (common_dir(cwd) / "aigit-mock-setup.json").is_file()
    dirs = [{"dir": d["dir"], "session": d["session"], "idle": d["idle"], "held": d["held"], "wrote": d.get("wrote", []), "alarms": []} for d in st["dirs"].values()]
    print(json.dumps({"ok": True, "installed": installed, "dirs": dirs, "alarms": [], "held": []}, ensure_ascii=False))
    return 0

def handle_mock_hold(cwd: str) -> int:
    st = load_state(cwd)
    d = st["dirs"].get(os.path.realpath(cwd), {})
    print(json.dumps({"ok": True, "holds": d.get("holds", [])}, ensure_ascii=False))
    return 0

args = sys.argv[1:]
cwd = os.getcwd()
if args[:2] == ["host", "setup"]:
    sys.exit(handle_host_setup(cwd))
if len(args) == 4 and args[:2] == ["host", "hook"]:
    sys.exit(handle_host_hook(cwd, args[2], args[3]))
if args and args[0] == "tell":
    sys.exit(handle_tell(cwd, args[1:]))
if args and args[0] == "status":
    sys.exit(handle_status(cwd))
if args and args[0] == "__mock_hold":
    sys.exit(handle_mock_hold(cwd))
sys.stderr.write(f"fake aigit-agent: unsupported {args}\n")
sys.exit(2)
'''


def write_exec(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class SmokeScriptTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-smoke-test-")).resolve()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_missing_bin_dir_binaries_exits_2(self):
        empty = self.tmp / "empty"
        empty.mkdir()
        r = subprocess.run(
            [sys.executable, str(SMOKE), "--bin-dir", str(empty)],
            capture_output=True, text=True, encoding="utf-8", timeout=20,
        )
        self.assertEqual(r.returncode, 2)
        self.assertIn("缺少可执行文件", r.stderr)

    def test_smoke_passes_against_mock_v1_binaries(self):
        bins = self.tmp / "bins"
        bins.mkdir()
        write_exec(bins / "aigit", FAKE_AIGIT)
        write_exec(bins / "aigit-setup", FAKE_SETUP)
        write_exec(bins / "aigit-agent", FAKE_AGENT)

        r = subprocess.run(
            [sys.executable, str(SMOKE), "--bin-dir", str(bins), "--adapter", str(ADAPTER), "--json"],
            capture_output=True, text=True, encoding="utf-8", timeout=45,
        )
        self.assertEqual(r.returncode, 0, f"stdout={r.stdout}\nstderr={r.stderr}")
        report = json.loads(r.stdout)
        self.assertTrue(report["ok"])
        self.assertEqual(len(report["steps"]), 3)

    def test_smoke_fails_cleanly_when_drop_ack_loses_todo(self):
        bins = self.tmp / "broken-bins"
        bins.mkdir()
        write_exec(bins / "aigit", FAKE_AIGIT)
        write_exec(bins / "aigit-setup", FAKE_SETUP)
        # Buggy base that deletes todos before receiving written:true receipt.
        buggy_agent = FAKE_AGENT.replace("if not ack and deliver_idx:", "if deliver_idx:")
        write_exec(bins / "aigit-agent", buggy_agent)

        r = subprocess.run(
            [sys.executable, str(SMOKE), "--bin-dir", str(bins), "--adapter", str(ADAPTER), "--json"],
            capture_output=True, text=True, encoding="utf-8", timeout=45,
        )
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("丢回执", report["error"])

    def test_smoke_fails_cleanly_when_anomalous_before_tool_short_circuits(self):
        bins = self.tmp / "ok-bins"
        bins.mkdir()
        write_exec(bins / "aigit", FAKE_AIGIT)
        write_exec(bins / "aigit-setup", FAKE_SETUP)
        write_exec(bins / "aigit-agent", FAKE_AGENT)
        # Buggy adapter that treats integer 0 as False in short-circuit check.
        buggy_adapter = self.tmp / "buggy-aigit-agent-demo"
        src = ADAPTER.read_text(encoding="utf-8").replace(
            'bg_unknown = args_malformed or any(not isinstance(v, bool) for v in bg_vals)',
            'bg_unknown = args_malformed or any(v not in (True, False) for v in bg_vals)',
        )
        self.assertNotEqual(src, ADAPTER.read_text(encoding="utf-8"))
        write_exec(buggy_adapter, src)

        r = subprocess.run(
            [sys.executable, str(SMOKE), "--bin-dir", str(bins), "--adapter", str(buggy_adapter), "--json"],
            capture_output=True, text=True, encoding="utf-8", timeout=45,
        )
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("run_in_background=0", report["error"])

    def test_smoke_fails_cleanly_when_adapter_guesses_unowned_same_content(self):
        bins = self.tmp / "ok-bins-own"
        bins.mkdir()
        write_exec(bins / "aigit", FAKE_AIGIT)
        write_exec(bins / "aigit-setup", FAKE_SETUP)
        write_exec(bins / "aigit-agent", FAKE_AGENT)
        buggy_adapter = self.tmp / "buggy-own-aigit-agent-demo"
        src = ADAPTER.read_text(encoding="utf-8").replace(
            'if ev["state"] != "valid":\n        if is_demo_template_bytes(raw, host_id, program):',
            'if ev["state"] != "valid":\n        if is_demo_template_bytes(raw, host_id, program):\n            return {"state": "installed", "git": git_info, "ev": ev}\n        if False:',
        )
        self.assertNotEqual(src, ADAPTER.read_text(encoding="utf-8"))
        write_exec(buggy_adapter, src)

        r = subprocess.run(
            [sys.executable, str(SMOKE), "--bin-dir", str(bins), "--adapter", str(buggy_adapter), "--json"],
            capture_output=True, text=True, encoding="utf-8", timeout=45,
        )
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("同路径重建", report["error"])


if __name__ == "__main__":
    unittest.main()
