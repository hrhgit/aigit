#!/usr/bin/env python3
"""Self-tests for the standalone aigit-agent-demo external host adapter.

Covers v1 protocol items 3 (setup), 4 (hook + fast short-circuit + ack/drop-ack),
and 5 (wake to temp inbox), with both failure scenarios and success controls.
Runs strictly in temporary directories and an isolated HOME.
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

MOCK_AGENT_SCRIPT = """#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_AGENT_LOG"]
cfg_path = os.environ["MOCK_AGENT_CFG"]
with open(cfg_path, "r", encoding="utf-8") as fh:
    cfg = json.load(fh)

rec = {"argv": sys.argv[1:], "cwd": os.getcwd(), "lines": []}
line1 = sys.stdin.readline()
if line1:
    rec["lines"].append(json.loads(line1))

if cfg.get("error"):
    resp = {"version": 1, "ok": False, "message": cfg["error"]}
    sys.stdout.write(json.dumps(resp, ensure_ascii=False) + "\\n")
    sys.stdout.flush()
    rec["outcome"] = "error"
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(rec, ensure_ascii=False) + "\\n")
    sys.exit(1)

ack = bool(cfg.get("ack", False))
reply = cfg.get("reply", {"kind": "nothing"})
first = {"version": 1, "ok": True, "reply": reply, "ack": ack}
sys.stdout.write(json.dumps(first, ensure_ascii=False) + "\\n")
sys.stdout.flush()

if ack:
    line2 = sys.stdin.readline()
    if line2:
        msg2 = json.loads(line2)
        rec["lines"].append(msg2)
        confirmed = msg2.get("version") == 1 and msg2.get("written") is True
        rec["todo_preserved"] = not confirmed
        second = {"version": 1, "ok": True, "confirmed": confirmed}
        sys.stdout.write(json.dumps(second, ensure_ascii=False) + "\\n")
        sys.stdout.flush()
    else:
        rec["eof_before_ack"] = True
        rec["todo_preserved"] = True

with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(rec, ensure_ascii=False) + "\\n")
sys.exit(0)
"""


def make_env(home: Path, extra: dict | None = None) -> dict:
    env = dict(os.environ)
    for k in (
        "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY",
        "AIGIT_EXE", "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN",
        "AIGIT_DEMO_DROP_ACK", "AIGIT_DEMO_WAKE_OUTCOME", "AIGIT_DEMO_HOST_ID",
        "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
    ):
        env.pop(k, None)
    env.update(
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"),
        GIT_CONFIG_NOSYSTEM="1",
    )
    if extra:
        env.update(extra)
    return env


def run_cmd(args, cwd: Path, env: dict, inp: str | None = None):
    return subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=20,
    )


def init_temp_repo(root: Path, env: dict) -> tuple[Path, Path]:
    repo = root / "repo"
    wt2 = root / "wt2"
    (repo / "src").mkdir(parents=True)
    for args in (
        ["git", "init", "-q", "-b", "main"],
        ["git", "config", "user.name", "demo-test"],
        ["git", "config", "user.email", "demo@example.invalid"],
    ):
        subprocess.run(args, cwd=str(repo), env=env, check=True)
    (repo / "src" / "a.txt").write_text("hello\n", encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=str(repo), env=env, check=True)
    subprocess.run(["git", "commit", "-qm", "init"], cwd=str(repo), env=env, check=True)
    subprocess.run(
        ["git", "worktree", "add", "-q", "-b", "wt2", str(wt2)],
        cwd=str(repo), env=env, check=True,
    )
    return repo, wt2


class DemoHostAdapterTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-host-test-"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.env = make_env(self.home)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _call_setup(self, req: dict, cwd: Path | None = None, extra_args=()):
        res = run_cmd(
            [str(ADAPTER), "setup", *extra_args],
            cwd or self.tmp,
            self.env,
            json.dumps(req),
        )
        return res, json.loads(res.stdout)

    def _setup_mock_agent(self, cfg: dict) -> tuple[Path, Path]:
        mock_bin = self.tmp / "mock-aigit-agent"
        log_path = self.tmp / "mock-agent.jsonl"
        cfg_path = self.tmp / "mock-agent-cfg.json"
        if log_path.exists():
            log_path.unlink()
        mock_bin.write_text(MOCK_AGENT_SCRIPT, encoding="utf-8")
        mock_bin.chmod(mock_bin.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        return mock_bin, log_path

    def _read_jsonl(self, path: Path) -> list[dict]:
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]

    def test_adapter_exists_and_executable(self):
        self.assertTrue(ADAPTER.is_file(), f"missing adapter: {ADAPTER}")
        self.assertTrue(os.access(ADAPTER, os.X_OK), "adapter must be executable (chmod +x)")

    def test_setup_lifecycle_idempotent_and_isolated(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        subprocess.run(
            ["git", "config", "--local", "aigit-agent.host.demo.path", str(ADAPTER)],
            cwd=str(repo), env=self.env, check=True,
        )
        # User files that must never be hidden or deleted.
        (wt2 / ".demo-host").mkdir()
        (wt2 / ".demo-host" / "user-skill.md").write_text("mine\n", encoding="utf-8")
        (repo / ".claude").mkdir()
        (repo / ".claude" / "settings.json").write_text('{"other":true}\n', encoding="utf-8")

        dirs = [str(repo), str(wt2)]
        base = {"version": 1, "id": "demo", "scope": "project", "dirs": dirs, "program": str(ADAPTER)}

        # 1. Read-only plan before install
        r, data = self._call_setup({**base, "op": "plan"}, repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        self.assertEqual(data["version"], 1)
        self.assertEqual(data["id"], "demo")
        self.assertEqual(data["scopes"], ["project"])
        self.assertEqual(data["wake"], {"can_wake": True, "checks_idle": True})
        self.assertEqual([i["dir"] for i in data["items"]], dirs)
        for item in data["items"]:
            self.assertFalse(item["installed"])
            self.assertTrue(item["changed"])
        self.assertFalse((repo / ".demo-host" / "aigit-agent.json").exists())
        self.assertFalse((wt2 / ".demo-host" / "aigit-agent.json").exists())

        # 2. First install
        r, data = self._call_setup({**base, "op": "install"}, repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        for item in data["items"]:
            self.assertTrue(item["installed"])
            self.assertTrue(item["changed"])

        cfg_repo = json.loads((repo / ".demo-host" / "aigit-agent.json").read_text(encoding="utf-8"))
        self.assertEqual(cfg_repo["program"], str(ADAPTER))
        self.assertEqual(cfg_repo["hooks"]["after_tool"][0], str(ADAPTER))
        self.assertEqual(cfg_repo["wake"]["command"], [str(ADAPTER), "wake"])

        # Installed config is ignored by git, but user's sibling file remains visible.
        st_repo = run_cmd(["git", "status", "--porcelain"], repo, self.env).stdout
        self.assertNotIn(".demo-host/aigit-agent.json", st_repo)
        st_wt2 = run_cmd(["git", "status", "--porcelain", "-uall"], wt2, self.env).stdout
        self.assertIn(".demo-host/user-skill.md", st_wt2)
        self.assertNotIn(".demo-host/aigit-agent.json", st_wt2)

        # 3. Check & second idempotent install
        r, data = self._call_setup({**base, "op": "check"}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue(all(i["installed"] and not i["changed"] for i in data["items"]))

        mtime_before = (repo / ".demo-host" / "aigit-agent.json").stat().st_mtime_ns
        r, data = self._call_setup({**base, "op": "install"}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue(all(i["installed"] and not i["changed"] for i in data["items"]))
        self.assertEqual((repo / ".demo-host" / "aigit-agent.json").stat().st_mtime_ns, mtime_before)

        # 4. Read-only remove_plan then remove
        r, data = self._call_setup({**base, "op": "remove_plan"}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue(all(i["installed"] and i["changed"] for i in data["items"]))
        self.assertTrue((repo / ".demo-host" / "aigit-agent.json").exists())

        r, data = self._call_setup({**base, "op": "remove"}, repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(all((not i["installed"]) and i["changed"] for i in data["items"]))
        self.assertFalse((repo / ".demo-host").exists())
        self.assertFalse((wt2 / ".demo-host" / "aigit-agent.json").exists())
        self.assertEqual((wt2 / ".demo-host" / "user-skill.md").read_text(encoding="utf-8"), "mine\n")
        self.assertEqual((repo / ".claude" / "settings.json").read_text(encoding="utf-8"), '{"other":true}\n')

        # User's git registration and isolated HOME remain untouched.
        reg = run_cmd(["git", "config", "--local", "--get", "aigit-agent.host.demo.path"], repo, self.env).stdout.strip()
        self.assertEqual(reg, str(ADAPTER))
        self.assertEqual(list(self.home.iterdir()), [])

        # 5. Second remove is idempotent
        r, data = self._call_setup({**base, "op": "remove"}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue(all((not i["installed"]) and (not i["changed"]) for i in data["items"]))

    def test_setup_rejects_unsupported_scope_and_invalid_requests(self):
        repo, _ = init_temp_repo(self.tmp, self.env)
        valid = {"version": 1, "id": "demo", "op": "plan", "scope": "project", "dirs": [str(repo)], "program": str(ADAPTER)}

        bad_cases = [
            {**valid, "scope": "global"},
            {**valid, "version": 2},
            {**valid, "version": True},
            {**valid, "id": "other"},
            {**valid, "id": "claude"},
            {**valid, "op": "upgrade"},
            {**valid, "dirs": ["relative/path"]},
            {**valid, "program": "relative/aigit-agent-demo"},
            {**valid, "program": str(self.tmp / "missing-adapter")},
        ]
        for req in bad_cases:
            r, data = self._call_setup(req, repo)
            self.assertNotEqual(r.returncode, 0, f"expected failure for {req}")
            self.assertFalse(data["ok"], f"expected ok=false for {req}")
            self.assertEqual(data["items"], [])
            self.assertEqual(data["scopes"], ["project"])

        r, data = self._call_setup(valid, repo, extra_args=("unexpected",))
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])

    def test_setup_protects_unowned_symlink_tracked_and_handles_drift(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        base = {"version": 1, "id": "demo", "scope": "project", "program": str(ADAPTER)}

        # A. Mixed/private user file in repo
        (repo / ".demo-host").mkdir()
        private_text = '{"managed_by":"aigit-agent-demo","secret":"keep-me"}\n'
        (repo / ".demo-host" / "aigit-agent.json").write_text(private_text, encoding="utf-8")

        for op in ("plan", "install"):
            r, data = self._call_setup({**base, "op": op, "dirs": [str(repo)]}, repo)
            self.assertNotEqual(r.returncode, 0)
            self.assertFalse(data["ok"])
            self.assertEqual((repo / ".demo-host" / "aigit-agent.json").read_text(encoding="utf-8"), private_text)

        r, data = self._call_setup({**base, "op": "remove", "dirs": [str(repo)]}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertEqual((repo / ".demo-host" / "aigit-agent.json").read_text(encoding="utf-8"), private_text)

        # B. Symlink in wt2
        target = self.tmp / "secret.json"
        target.write_text('{"secret":1}\n', encoding="utf-8")
        (wt2 / ".demo-host").mkdir()
        os.symlink(str(target), str(wt2 / ".demo-host" / "aigit-agent.json"))
        r, data = self._call_setup({**base, "op": "install", "dirs": [str(wt2)]}, wt2)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])
        r, data = self._call_setup({**base, "op": "remove", "dirs": [str(wt2)]}, wt2)
        self.assertEqual(r.returncode, 0)
        self.assertTrue((wt2 / ".demo-host" / "aigit-agent.json").is_symlink())
        self.assertEqual(target.read_text(encoding="utf-8"), '{"secret":1}\n')

        # C. Git-tracked file in wt2
        (wt2 / ".demo-host" / "aigit-agent.json").unlink()
        (wt2 / ".demo-host" / "aigit-agent.json").write_text('{"tracked":true}\n', encoding="utf-8")
        subprocess.run(["git", "add", "-f", ".demo-host/aigit-agent.json"], cwd=str(wt2), env=self.env, check=True)
        subprocess.run(["git", "commit", "-qm", "track"], cwd=str(wt2), env=self.env, check=True)
        r, data = self._call_setup({**base, "op": "install", "dirs": [str(wt2)]}, wt2)
        self.assertNotEqual(r.returncode, 0)
        r, data = self._call_setup({**base, "op": "remove", "dirs": [str(wt2)]}, wt2)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertTrue((wt2 / ".demo-host" / "aigit-agent.json").is_file())

        # Another target in the same repository must see wt2's tracked path too.
        (repo / ".demo-host" / "aigit-agent.json").unlink()
        r, data = self._call_setup({**base, "op": "install", "dirs": [str(repo)]}, repo)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])
        self.assertFalse((repo / ".demo-host" / "aigit-agent.json").exists())

    def test_owned_file_with_drifted_program_updates_cleanly(self):
        repo, _ = init_temp_repo(self.tmp, self.env)
        base = {"version": 1, "id": "demo", "scope": "project", "program": str(ADAPTER)}
        old_adapter = self.tmp / "old-aigit-agent-demo"
        shutil.copy2(ADAPTER, old_adapter)
        r, _ = self._call_setup({**base, "op": "install", "dirs": [str(repo)], "program": str(old_adapter)}, repo)
        self.assertEqual(r.returncode, 0)
        r, data = self._call_setup({**base, "op": "check", "dirs": [str(repo)]}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["installed"])
        r, data = self._call_setup({**base, "op": "install", "dirs": [str(repo)]}, repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue(data["items"][0]["installed"])
        self.assertTrue(data["items"][0]["changed"])

    def test_hook_before_tool_short_circuit_and_full_paths(self):
        wd = self.tmp / "wd"
        wd.mkdir()

        # Ordinary BeforeTool (edit, read) must short-circuit with ZERO base calls.
        no_base_env = make_env(self.home, {"AIGIT_AGENT_BIN": str(self.tmp / "must-not-run")})
        for tool_name in ("edit", "read"):
            payload = {"hook": "before_tool", "session": "s1", "cwd": str(wd), "tool_name": tool_name, "tool_input": {"path": "a.txt"}}
            r = run_cmd([str(ADAPTER), "hook", "before_tool"], wd, no_base_env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, "")

        # Hook-name mismatch between CLI and payload fails with exit 2 (no short-circuit).
        mismatch = {"hook": "after_tool", "session": "s1", "cwd": str(wd), "tool_name": "edit", "tool_input": {"path": "a.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], wd, no_base_env, json.dumps(mismatch))
        self.assertEqual(r.returncode, 2)

        # Whole-file write, shell, background edit, and unknown tool MUST call base.
        mock_bin, log_path = self._setup_mock_agent({"ack": False, "reply": {"kind": "deny", "reason": "unread caught-up"}})
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_AGENT_LOG": str(log_path),
            "MOCK_AGENT_CFG": str(self.tmp / "mock-agent-cfg.json"),
        })

        write_ev = {"hook": "before_tool", "session": "s1", "cwd": str(wd), "tool_name": "write", "tool_input": {"path": "a.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], wd, env, json.dumps(write_ev))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), {"action": "deny", "reason": "unread caught-up"})

        for ev in (
            {"hook": "before_tool", "session": "s1", "cwd": str(wd), "tool_name": "shell", "tool_input": {"command": "pytest"}},
            {"hook": "before_tool", "session": "s1", "cwd": str(wd), "tool_name": "edit", "tool_input": {"path": "a.txt", "run_in_background": True}},
            {"hook": "before_tool", "session": "s1", "cwd": str(wd), "tool_name": "custom_tool", "tool_input": {}},
        ):
            r = run_cmd([str(ADAPTER), "hook"], wd, env, json.dumps(ev))
            self.assertEqual(r.returncode, 0, r.stderr)

        logs = self._read_jsonl(log_path)
        self.assertEqual(len(logs), 4)
        self.assertEqual(logs[0]["argv"], ["host", "hook", "demo", str(ADAPTER)])
        self.assertEqual(logs[0]["cwd"], str(wd))
        self.assertEqual(logs[0]["lines"][0]["event"]["tool"]["whole_file_writes"], ["a.txt"])
        self.assertTrue(logs[0]["lines"][0]["replies"]["deny"])
        self.assertTrue(logs[1]["lines"][0]["foreground_hold"])
        self.assertEqual(logs[1]["lines"][0]["event"]["tool"]["command"], "pytest")
        self.assertIsNone(logs[1]["lines"][0]["event"]["tool"]["writes"])
        self.assertTrue(logs[2]["lines"][0]["event"]["tool"]["background"])
        for entry in logs:
            req = entry["lines"][0]
            self.assertEqual(req["version"], 1)
            self.assertEqual(req["event"]["host"], "demo")
            self.assertIn("raw", req["event"])
            self.assertIsNone(req["event"]["raw"])
            self.assertEqual(req["wake"], {"can_wake": True, "checks_idle": True})

    def test_hook_session_edit_cannot_deliver_and_turn_end(self):
        wd = self.tmp / "wd"
        wd.mkdir()
        inbox = str(self.tmp / "inbox.jsonl")
        mock_bin, log_path = self._setup_mock_agent({"ack": False, "reply": {"kind": "context", "text": "hi"}})
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_AGENT_LOG": str(log_path),
            "MOCK_AGENT_CFG": str(self.tmp / "mock-agent-cfg.json"),
        })

        events = [
            {"hook": "session_start", "session": "s1", "cwd": str(wd), "source": "startup", "wake_inbox": inbox},
            {"hook": "after_tool", "session": "s1", "cwd": str(wd), "tool_name": "edit", "tool_input": {"path": "src/a.txt"}, "ok": True},
            {"hook": "after_tool", "session": "s1", "cwd": str(wd), "tool_name": "read", "tool_input": {"path": "src/a.txt", "start_line": 2, "end_line": 8}, "ok": True},
            {"hook": "after_tool", "session": "s1", "cwd": str(wd), "tool_name": "edit", "tool_input": {"path": "src/b.txt"}, "can_reply": False},
            {"hook": "turn_end_final", "session": "s1", "cwd": str(wd), "outcome": "normal", "background": False},
            {"hook": "session_end", "session": "s1", "cwd": str(wd)},
        ]
        outs = []
        for ev in events:
            r = run_cmd([str(ADAPTER), "hook"], wd, env, json.dumps(ev))
            self.assertEqual(r.returncode, 0, r.stderr)
            outs.append(r.stdout)

        self.assertEqual(json.loads(outs[0]), {"action": "context", "text": "hi"})
        self.assertEqual(outs[3:], ["", "", ""])
        logs = self._read_jsonl(log_path)
        self.assertEqual(len(logs), 6)
        self.assertEqual(logs[0]["lines"][0]["session_source"], "startup")
        self.assertEqual(logs[0]["lines"][0]["wake_witness"], {"kind": "address", "address": inbox})
        self.assertEqual(logs[1]["lines"][0]["event"]["tool"]["writes"], ["src/a.txt"])
        self.assertEqual(logs[2]["lines"][0]["event"]["tool"]["writes"], [])
        self.assertEqual(logs[2]["lines"][0]["event"]["tool"]["read_ranges"], [{"path": "src/a.txt", "start": 2, "end": 8}])
        self.assertEqual(logs[3]["lines"][0]["replies"], {"context": False, "deny": False, "continue": False})
        self.assertFalse(logs[4]["lines"][0]["event"]["turn_end"]["can_continue"])
        self.assertEqual(logs[4]["lines"][0]["replies"], {"context": False, "deny": False, "continue": False})
        self.assertEqual(logs[5]["lines"][0]["wake_witness"], {"kind": "keep"})

    def test_hook_ack_confirmed_drop_ack_and_base_error(self):
        wd = self.tmp / "wd"
        wd.mkdir()
        ev = {"hook": "turn_end", "session": "s1", "cwd": str(wd), "outcome": "normal", "background": False, "can_continue": True}

        # 1. Confirmed ack=true flow
        mock_bin, log_path = self._setup_mock_agent({"ack": True, "reply": {"kind": "continue", "reason": "fix todo"}})
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_AGENT_LOG": str(log_path),
            "MOCK_AGENT_CFG": str(self.tmp / "mock-agent-cfg.json"),
        })
        r = run_cmd([str(ADAPTER), "hook", "turn_end"], wd, env, json.dumps(ev))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), {"action": "continue", "reason": "fix todo"})
        logs = self._read_jsonl(log_path)
        self.assertEqual(len(logs[0]["lines"]), 2)
        self.assertEqual(logs[0]["lines"][1], {"version": 1, "written": True})
        self.assertFalse(logs[0]["todo_preserved"])

        # 2. Injected drop_ack (via payload fault) -> disconnect without receipt
        log_path.unlink()
        r = run_cmd([str(ADAPTER), "hook", "turn_end"], wd, env, json.dumps({**ev, "fault": "drop_ack"}))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(r.stdout, "")
        logs = self._read_jsonl(log_path)
        self.assertTrue(logs[0].get("eof_before_ack"))
        self.assertTrue(logs[0].get("todo_preserved"))

        # 3. Injected drop_ack_after_write (via env) -> native reply written, no receipt
        log_path.unlink()
        env_drop = dict(env, AIGIT_DEMO_DROP_ACK="after_write")
        r = run_cmd([str(ADAPTER), "hook", "turn_end"], wd, env_drop, json.dumps(ev))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(json.loads(r.stdout), {"action": "continue", "reason": "fix todo"})
        logs = self._read_jsonl(log_path)
        self.assertTrue(logs[0].get("eof_before_ack"))
        self.assertTrue(logs[0].get("todo_preserved"))

        # 4. Base returns ok=false error
        mock_bin, log_path = self._setup_mock_agent({"error": "host id not registered"})
        r = run_cmd([str(ADAPTER), "hook", "turn_end"], wd, env, json.dumps(ev))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(r.stdout, "")
        self.assertIn("host id not registered", r.stderr)

    def test_wake_inbox_delivery_session_guard_and_faults(self):
        wd = self.tmp / "wd"
        inbox_dir = self.tmp / "inbox"
        wd.mkdir()
        inbox_dir.mkdir()
        inbox_file = inbox_dir / "demo.jsonl"

        def call_wake(req: dict, extra_env: dict | None = None, extra_args=()):
            env = make_env(self.home, extra_env)
            r = run_cmd([str(ADAPTER), "wake", *extra_args], wd, env, json.dumps(req))
            return r, json.loads(r.stdout)

        # 1. Plain path delivery
        base = {"version": 1, "id": "demo", "session": "s1", "dir": str(wd), "address": str(inbox_file), "text": "handle todo"}
        r, data = call_wake(base)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(data["version"], 1)
        self.assertEqual(data["id"], "demo")
        self.assertEqual(data["outcome"], "delivered")
        items = self._read_jsonl(inbox_file)
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]["session"], "s1")
        self.assertEqual(items[0]["text"], "handle todo")
        self.assertNotIn("token", items[0])

        # 2. Session-bound address refuses mismatched session
        bound = json.dumps({"inbox": str(inbox_file), "session": "s1"})
        r, data = call_wake({**base, "session": "s2", "address": bound})
        self.assertEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "failed")
        self.assertEqual(len(self._read_jsonl(inbox_file)), 1)

        # 3. Null address and missing parent dir fail cleanly
        r, data = call_wake({**base, "address": None})
        self.assertEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "failed")
        r, data = call_wake({**base, "address": str(self.tmp / "no-such-dir" / "x.jsonl")})
        self.assertEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "failed")

        # 4. Uncertain and failed fault injection
        r, data = call_wake(base, extra_env={"AIGIT_DEMO_WAKE_OUTCOME": "uncertain"})
        self.assertEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "uncertain")
        self.assertEqual(len(self._read_jsonl(inbox_file)), 2)
        self.assertTrue(self._read_jsonl(inbox_file)[-1].get("uncertain"))

        r, data = call_wake(base, extra_env={"AIGIT_DEMO_WAKE_OUTCOME": "failed"})
        self.assertEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "failed")
        self.assertEqual(len(self._read_jsonl(inbox_file)), 2)

        # 5. Protocol validation errors exit non-zero
        for bad in (
            {**base, "version": 2},
            {**base, "id": "other"},
            {**base, "session": ""},
            {**base, "text": "   "},
        ):
            r, data = call_wake(bad)
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(data["outcome"], "failed")
        r, data = call_wake(base, extra_args=("extra",))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(data["outcome"], "failed")


if __name__ == "__main__":
    unittest.main()
