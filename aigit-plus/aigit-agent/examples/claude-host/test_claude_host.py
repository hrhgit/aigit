#!/usr/bin/env python3
"""Unit tests for the standalone `aigit-agent-claude-code` adapter.

Covers:
  - Duplicate JSON keys in hook input, setup input, wake input, and base replies
  - Exact 9 supported hooks vs explicit errors for unknown/mismatched hooks
  - Claude Code field mapping -> v1 HookInput single-frame request
  - Native Claude Code JSON reply mapping (nothing/context/deny/continue + rejects)
  - Zero-write capability-only setup (plan/install/check/remove_plan/remove)
  - Ordinary PreToolUse 0-process fast short-circuit vs hold/whole-file delivery

Runs strictly in isolated temporary directories without touching real host config.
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
ADAPTER = DIR / "aigit-agent-claude-code"

MOCK_AGENT = """#!/usr/bin/env python3
import json, os, sys

cfg = json.loads(Path_read := open(os.environ["MOCK_CFG"], encoding="utf-8").read())
log_path = os.environ["MOCK_LOG"]
rec = {"argv": sys.argv[1:], "cwd": os.getcwd(), "frames": []}

line1 = sys.stdin.buffer.readline()
if line1:
    rec["frames"].append(json.loads(line1.decode("utf-8")))

if "raw_resp1" in cfg:
    sys.stdout.buffer.write(cfg["raw_resp1"].encode("utf-8"))
    sys.stdout.buffer.flush()
elif cfg.get("error"):
    resp = {"version": 1, "ok": False, "message": cfg["error"]}
    sys.stdout.buffer.write((json.dumps(resp, ensure_ascii=False) + "\\n").encode("utf-8"))
    sys.stdout.buffer.flush()
    open(log_path, "a", encoding="utf-8").write(json.dumps(rec, ensure_ascii=False) + "\\n")
    sys.exit(1)
else:
    resp = {
        "version": cfg.get("resp1_version", 1),
        "ok": True,
        "reply": cfg.get("reply", {"kind": "nothing"}),
        "ack": cfg.get("ack", False),
    }
    sys.stdout.buffer.write((json.dumps(resp, ensure_ascii=False) + "\\n").encode("utf-8"))
    sys.stdout.buffer.flush()

if cfg.get("expect_ack") or cfg.get("ack") is True:
    line2 = sys.stdin.buffer.readline()
    if line2:
        rec["raw_ack"] = line2.decode("utf-8", errors="replace")
        try:
            msg2 = json.loads(line2.decode("utf-8"))
            rec["frames"].append(msg2)
            confirmed = msg2.get("version") == 1 and msg2.get("written") is True
        except Exception:
            confirmed = False
        if "raw_resp2" in cfg:
            sys.stdout.buffer.write(cfg["raw_resp2"].encode("utf-8"))
            sys.stdout.buffer.flush()
        else:
            r2 = {"version": cfg.get("resp2_version", 1), "ok": True, "confirmed": confirmed}
            sys.stdout.buffer.write((json.dumps(r2, ensure_ascii=False) + "\\n").encode("utf-8"))
            sys.stdout.buffer.flush()
    else:
        rec["eof_before_ack"] = True

open(log_path, "a", encoding="utf-8").write(json.dumps(rec, ensure_ascii=False) + "\\n")
sys.exit(cfg.get("exit_code", 0))
"""

STRIP_VARS = (
    "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "AIGIT_EXE",
    "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN", "AIGIT_CLAUDE_HOST_TIMEOUT",
    "CLAUDE_CONFIG_DIR", "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN", "CODEX_HOME", "DSH_HOME",
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX",
)


def make_env(home: Path, extra: dict | None = None) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in STRIP_VARS}
    env.update(
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"),
        GIT_CONFIG_NOSYSTEM="1",
    )
    if extra:
        env.update(extra)
    return env


def write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def run_cmd(args: list[str], cwd: Path, env: dict, inp: str | None = None, timeout: float = 15):
    return subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=timeout,
    )


def tree_snapshot(root: Path) -> dict[str, bytes | str]:
    snap: dict[str, bytes | str] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        rel_dir = os.path.relpath(dirpath, root)
        snap[f"D:{rel_dir}"] = ""
        for name in filenames:
            p = Path(dirpath) / name
            rel = os.path.relpath(p, root)
            snap[f"F:{rel}"] = p.read_bytes() if not p.is_symlink() else f"L:{os.readlink(p)}"
    return snap


class ClaudeHostUnitTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-unit-"))
        self.home = self.tmp / "home"
        self.wd = self.tmp / "wd"
        self.home.mkdir()
        self.wd.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _mock_env(self, cfg: dict) -> tuple[dict, Path]:
        mock_bin = self.tmp / "mock-aigit-agent"
        cfg_path = self.tmp / "mock-cfg.json"
        log_path = self.tmp / "mock-log.jsonl"
        if log_path.exists():
            log_path.unlink()
        write_exec(mock_bin, MOCK_AGENT)
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_CFG": str(cfg_path),
            "MOCK_LOG": str(log_path),
        })
        return env, log_path

    def _read_logs(self, path: Path) -> list[dict]:
        if not path.exists():
            return []
        return [json.loads(ln) for ln in path.read_text(encoding="utf-8").splitlines() if ln.strip()]

    def _trap_env(self) -> tuple[dict, Path]:
        trap_dir = self.tmp / "trap"
        trap_dir.mkdir(exist_ok=True)
        trap_log = self.tmp / "trap.log"
        if trap_log.exists():
            trap_log.unlink()
        for name in ("aigit-agent", "aigit", "git"):
            write_exec(
                trap_dir / name,
                "#!/bin/sh\n"
                f'printf "%s\\n" {name} >> "$CLAUDE_TRAP_LOG"\n'
                "exit 97\n",
            )
        env = make_env(self.home, {
            "PATH": f"{trap_dir}{os.pathsep}{os.environ.get('PATH', '')}",
            "AIGIT_AGENT_BIN": str(trap_dir / "aigit-agent"),
            "AIGIT_EXE": str(trap_dir / "aigit"),
            "CLAUDE_TRAP_LOG": str(trap_log),
        })
        return env, trap_log

    def test_executable_entry_exists(self):
        self.assertTrue(ADAPTER.is_file(), f"missing {ADAPTER}")
        self.assertTrue(os.access(ADAPTER, os.X_OK), f"{ADAPTER} must be executable")

    def test_duplicate_keys_rejected_in_hook_setup_wake_and_base_reply(self):
        env, trap_log = self._trap_env()
        # 1. Top-level duplicate key in Claude hook input
        r1 = run_cmd(
            [str(ADAPTER), "hook", "SessionStart"], self.wd, env,
            '{"hook_event_name":"SessionStart","hook_event_name":"Stop","session_id":"s1"}',
        )
        self.assertNotEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout, "")
        self.assertIn("重复", r1.stderr)

        # 2. Nested duplicate key inside tool_input (even for ordinary Read) must fail, never short-circuit
        r2 = run_cmd(
            [str(ADAPTER), "hook", "PreToolUse"], self.wd, env,
            '{"hook_event_name":"PreToolUse","session_id":"s1","tool_name":"Read",'
            '"tool_input":{"file_path":"a.txt","file_path":"b.txt"}}',
        )
        self.assertNotEqual(r2.returncode, 0)
        self.assertEqual(r2.stdout, "")
        self.assertIn("重复", r2.stderr)
        self.assertFalse(trap_log.exists(), "duplicate keys must fail before launching base")

        # 3. Duplicate key in setup stdin
        r3 = run_cmd(
            [str(ADAPTER), "setup"], self.wd, env,
            '{"version":1,"version":1,"id":"claude-code","op":"plan","scope":"project",'
            f'"dirs":["{self.wd}"],"program":"{ADAPTER}"}}',
        )
        self.assertNotEqual(r3.returncode, 0)
        s3 = json.loads(r3.stdout)
        self.assertFalse(s3["ok"])
        self.assertIn("重复", s3["message"])

        # 4. Duplicate key in wake stdin
        r4 = run_cmd(
            [str(ADAPTER), "wake"], self.wd, env,
            '{"version":1,"id":"claude-code","id":"claude-code","session":"s1","dir":"/tmp","text":"hi"}',
        )
        self.assertNotEqual(r4.returncode, 0)
        w4 = json.loads(r4.stdout)
        self.assertEqual(w4["outcome"], "failed")

        # 5. Duplicate key in base reply 1
        menv, log_path = self._mock_env({
            "raw_resp1": '{"version":1,"ok":true,"ack":false,"ack":true,"reply":{"kind":"context","text":"hi"}}\n',
            "expect_ack": True,
        })
        r5 = run_cmd(
            [str(ADAPTER), "hook", "SessionStart"], self.wd, menv,
            json.dumps({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd)}),
        )
        self.assertNotEqual(r5.returncode, 0)
        self.assertEqual(r5.stdout, "")
        logs5 = self._read_logs(log_path)
        self.assertEqual(len(logs5), 1)
        self.assertTrue(logs5[0].get("eof_before_ack"), f"must not send written:true on dup reply1: {logs5}")

        # 6. Duplicate key in base confirm reply 2
        menv2, _ = self._mock_env({
            "ack": True,
            "reply": {"kind": "continue", "reason": "请修测试"},
            "raw_resp2": '{"version":1,"ok":true,"confirmed":false,"confirmed":true}\n',
        })
        r6 = run_cmd(
            [str(ADAPTER), "hook", "Stop"], self.wd, menv2,
            json.dumps({"hook_event_name": "Stop", "session_id": "s1", "cwd": str(self.wd)}),
        )
        self.assertNotEqual(r6.returncode, 0)

    def test_unknown_and_mismatched_hooks_explicitly_error(self):
        env, trap_log = self._trap_env()
        unknowns = [
            "PostToolBatch", "SubagentStart", "Notification", "PreCompact",
            "PostCompact", "PermissionRequest", "FutureUnknownEvent",
        ]
        for name in unknowns:
            r = run_cmd(
                [str(ADAPTER), "hook", name], self.wd, env,
                json.dumps({"hook_event_name": name, "session_id": "s1", "cwd": str(self.wd)}),
            )
            self.assertNotEqual(r.returncode, 0, f"unknown hook {name} must fail")
            self.assertEqual(r.stdout, "", f"unknown hook {name} must not emit stdout")
            self.assertTrue(r.stderr.strip(), f"unknown hook {name} must explain error on stderr")

        # CLI vs payload mismatch
        rm = run_cmd(
            [str(ADAPTER), "hook", "Stop"], self.wd, env,
            json.dumps({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd)}),
        )
        self.assertEqual(rm.returncode, 2)
        self.assertEqual(rm.stdout, "")

        # Missing hook in both CLI and payload
        r_missing = run_cmd([str(ADAPTER), "hook"], self.wd, env, json.dumps({"session_id": "s1"}))
        self.assertNotEqual(r_missing.returncode, 0)
        self.assertFalse(trap_log.exists(), "unknown/mismatched hooks must never spawn base")

    def test_all_nine_supported_hooks_map_to_v1_single_frame(self):
        env, log_path = self._mock_env({"ack": False, "reply": {"kind": "nothing"}})
        cases = [
            ("SessionStart", {"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd), "source": "resume"}, "session_start", {"context": True, "deny": False, "continue": False}),
            ("SessionEnd", {"hook_event_name": "SessionEnd", "session_id": "s1", "cwd": str(self.wd)}, "session_end", {"context": False, "deny": False, "continue": False}),
            ("UserPromptSubmit", {"hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": str(self.wd)}, "turn_start", {"context": True, "deny": False, "continue": False}),
            ("PreToolUse", {"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_use_id": "tu-1", "tool_input": {"command": "pytest"}}, "before_tool", {"context": True, "deny": True, "continue": False}),
            ("PostToolUse", {"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": "src/a.rs"}, "tool_response": {"ok": True}}, "after_tool", {"context": True, "deny": False, "continue": False}),
            ("PostToolUseFailure", {"hook_event_name": "PostToolUseFailure", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_input": {"command": "false"}, "error": "exit 1"}, "after_tool", {"context": True, "deny": False, "continue": False}),
            ("Stop", {"hook_event_name": "Stop", "session_id": "s1", "cwd": str(self.wd), "stop_reason": "end_turn", "background_tasks": []}, "turn_end", {"context": False, "deny": False, "continue": True}),
            ("StopFailure", {"hook_event_name": "StopFailure", "session_id": "s1", "cwd": str(self.wd), "stop_reason": "rate_limit"}, "turn_end", {"context": False, "deny": False, "continue": False}),
            ("SubagentStop", {"hook_event_name": "SubagentStop", "session_id": "s1", "cwd": str(self.wd), "agent_id": "sub-1", "agent_type": "worker", "stop_reason": "end_turn"}, "turn_end", {"context": False, "deny": False, "continue": True}),
        ]
        for hook_name, payload, want_moment, want_replies in cases:
            if log_path.exists():
                log_path.unlink()
            r = run_cmd([str(ADAPTER), "hook", hook_name], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"{hook_name}: {r.stderr}")
            self.assertEqual(r.stdout, "")
            logs = self._read_logs(log_path)
            self.assertEqual(len(logs), 1, hook_name)
            self.assertEqual(logs[0]["argv"], ["host", "hook", "claude-code", str(ADAPTER)])
            self.assertEqual(os.path.realpath(logs[0]["cwd"]), os.path.realpath(self.wd))
            req = logs[0]["frames"][0]
            self.assertEqual(req["version"], 1)
            self.assertEqual(req["event"]["host"], "claude-code")
            self.assertEqual(req["event"]["moment"], want_moment)
            self.assertEqual(req["event"]["hook_name"], hook_name)
            self.assertEqual(req["event"]["session"], "s1")
            self.assertIsNone(req["event"]["raw"])
            self.assertEqual(req["replies"], want_replies)
            self.assertIs(req["before_model"], False)
            self.assertEqual(req["wake"], {"can_wake": False, "checks_idle": False})
            self.assertEqual(req["wake_witness"], {"kind": "keep"})

        # Check specific field mappings (including invoking `hook` without CLI hook name)
        # Stop with error stop_reason -> outcome="failed"
        log_path.unlink()
        r_err = run_cmd(
            [str(ADAPTER), "hook"], self.wd, env,
            json.dumps({"hook_event_name": "Stop", "session_id": "s1", "cwd": str(self.wd), "stop_reason": "max_tokens"}),
        )
        self.assertEqual(r_err.returncode, 0, r_err.stderr)
        self.assertEqual(self._read_logs(log_path)[0]["frames"][0]["event"]["turn_end"]["outcome"], "failed")

    def test_native_claude_reply_mappings_and_disallowed_rejections(self):
        # 1. Context across all 5 context-capable hooks
        for hook_name, extra in (
            ("SessionStart", {}),
            ("UserPromptSubmit", {}),
            ("PreToolUse", {"tool_name": "Write", "tool_input": {"file_path": "a.txt"}}),
            ("PostToolUse", {"tool_name": "Edit", "tool_input": {"file_path": "a.txt"}, "tool_response": {}}),
            ("PostToolUseFailure", {"tool_name": "Bash", "tool_input": {"command": "false"}}),
        ):
            env, _ = self._mock_env({"ack": False, "reply": {"kind": "context", "text": f"ctx-{hook_name}"}})
            r = run_cmd(
                [str(ADAPTER), "hook", hook_name], self.wd, env,
                json.dumps({"hook_event_name": hook_name, "session_id": "s1", "cwd": str(self.wd), **extra}),
            )
            self.assertEqual(r.returncode, 0, f"{hook_name}: {r.stderr}")
            self.assertEqual(
                json.loads(r.stdout),
                {"hookSpecificOutput": {"hookEventName": hook_name, "additionalContext": f"ctx-{hook_name}"}},
            )

        # 2. Deny on PreToolUse
        env_d, _ = self._mock_env({"ack": False, "reply": {"kind": "deny", "reason": "未读 caught-up 文件"}})
        rd = run_cmd(
            [str(ADAPTER), "hook", "PreToolUse"], self.wd, env_d,
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Write", "tool_input": {"file_path": "a.txt"}}),
        )
        self.assertEqual(rd.returncode, 0, rd.stderr)
        self.assertEqual(
            json.loads(rd.stdout),
            {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "未读 caught-up 文件"}},
        )

        # 3. Continue on Stop and SubagentStop
        for hook_name, extra in (("Stop", {}), ("SubagentStop", {"agent_id": "sub-1"})):
            env_c, _ = self._mock_env({"ack": True, "reply": {"kind": "continue", "reason": "先处理冲突"}})
            rc = run_cmd(
                [str(ADAPTER), "hook", hook_name], self.wd, env_c,
                json.dumps({"hook_event_name": hook_name, "session_id": "s1", "cwd": str(self.wd), **extra}),
            )
            self.assertEqual(rc.returncode, 0, rc.stderr)
            self.assertEqual(json.loads(rc.stdout), {"decision": "block", "reason": "先处理冲突"})

        # 4. Disallowed replies must fail without emitting stdout or confirming ack
        bad_combos = [
            ("StopFailure", {}, {"kind": "continue", "reason": "nope"}),
            ("SessionEnd", {}, {"kind": "context", "text": "nope"}),
            ("PostToolUse", {"tool_name": "Edit", "tool_input": {"file_path": "a.txt"}}, {"kind": "deny", "reason": "nope"}),
            ("Stop", {}, {"kind": "context", "text": "nope"}),
            ("Stop", {}, {"kind": "unknown_kind", "reason": "nope"}),
            ("Stop", {}, {"kind": "nothing"}),
        ]
        for hook_name, extra, reply in bad_combos:
            env_b, log_path = self._mock_env({"ack": True, "reply": reply})
            rb = run_cmd(
                [str(ADAPTER), "hook", hook_name], self.wd, env_b,
                json.dumps({"hook_event_name": hook_name, "session_id": "s1", "cwd": str(self.wd), **extra}),
            )
            self.assertNotEqual(rb.returncode, 0, f"disallowed {hook_name}+{reply} must fail")
            self.assertEqual(rb.stdout, "")
            logs = self._read_logs(log_path)
            self.assertEqual(len(logs), 1)
            ack_frames = logs[0]["frames"][1:]
            if ack_frames:
                self.assertIs(ack_frames[0]["written"], False)

    def test_ordinary_pre_tool_use_short_circuits_zero_processes(self):
        env, trap_log = self._trap_env()
        for tool_name, tool_input in (
            ("Read", {"file_path": "src/a.rs"}),
            ("Edit", {"file_path": "src/a.rs", "old_string": "a", "new_string": "b"}),
            ("Grep", {"path": "src", "pattern": "foo"}),
            ("Glob", {"path": "src", "pattern": "*.rs"}),
        ):
            r = run_cmd(
                [str(ADAPTER), "hook", "PreToolUse"], self.wd, env,
                json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": tool_name, "tool_input": tool_input}),
            )
            self.assertEqual(r.returncode, 0, f"{tool_name}: {r.stderr}")
            self.assertEqual(r.stdout, "")
            self.assertEqual(r.stderr, "")
        self.assertFalse(trap_log.exists(), "ordinary PreToolUse must launch 0 base processes")

    def test_pre_tool_fast_path_skips_heavy_modules_and_keeps_strict_checks(self):
        forbidden = {
            "claude_host.setup_check",
            "claude_host.hook_command",
            "claude_host.lineage",
            "claude_host.json_wire",
        }
        trap_env, trap_log = self._trap_env()
        fast_cases = (
            (
                ["hook", "PreToolUse"],
                {"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": "src/a.rs"}},
            ),
            (
                ["hook", "PreToolUse"],
                {
                    "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd),
                    "agent_id": "sub-fast", "transcript_path": str(self.tmp / "s1.jsonl"),
                    "tool_name": "Edit", "tool_input": {"file_path": "src/a.rs"},
                },
            ),
            (
                ["hook"],
                {"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": "src/a.rs"}},
            ),
        )
        for cli_args, payload in fast_cases:
            r = run_cmd([sys.executable, "-S", "-X", "importtime", str(ADAPTER), *cli_args], self.wd, trap_env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, "")
            imported = {
                ln.split("|", 2)[2].strip()
                for ln in r.stderr.splitlines()
                if ln.startswith("import time:") and ln.count("|") >= 2
            }
            self.assertIn("claude_host.hooks", imported)
            self.assertIn("claude_host.strict_json", imported)
            self.assertEqual(imported & forbidden, set(), f"unexpected heavy imports for {cli_args}: {sorted(imported & forbidden)}")
        self.assertFalse(trap_log.exists(), "ordinary Edit PreToolUse must launch 0 base processes")

        # Strict validation (dup key, NaN, >4 MiB cap, bad field types, bad cwd/session) still rejects on Edit fast path
        oversized = '{"hook_event_name":"PreToolUse","session_id":"s1","tool_name":"Edit","tool_input":{"file_path":"a.rs","pad":"' + ("x" * (4 * 1024 * 1024 + 64)) + '"}}'
        bad_inputs = (
            '{"hook_event_name":"PreToolUse","tool_name":"Edit","tool_name":"Edit","tool_input":{"file_path":"a.rs"}}',
            '{"hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"a.rs","n":NaN}}',
            oversized,
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": 123}}),
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": "relative/dir", "tool_name": "Edit", "tool_input": {"file_path": "a.rs"}}),
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1\ns2", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": "a.rs"}}),
        )
        for idx, raw in enumerate(bad_inputs):
            rb = run_cmd([str(ADAPTER), "hook", "PreToolUse"], self.wd, trap_env, raw)
            self.assertNotEqual(rb.returncode, 0, f"bad_inputs[{idx}] must be rejected")
            self.assertEqual(rb.stdout, "")
        self.assertFalse(trap_log.exists(), "invalid Edit PreToolUse must reject without launching base")

        # Non-short-circuit PreToolUse (Write, Bash, background Edit, Monitor) must still reach base
        mock_env, log_path = self._mock_env({"ack": False, "reply": {"kind": "nothing"}})
        for tool_name, tool_input in (
            ("Write", {"file_path": "src/a.rs", "content": "hi"}),
            ("Bash", {"command": "echo hi"}),
            ("Edit", {"file_path": "src/a.rs", "run_in_background": True}),
            ("Monitor", {"command": "tail -f log"}),
        ):
            if log_path.exists():
                log_path.unlink()
            rp = run_cmd(
                [str(ADAPTER), "hook", "PreToolUse"], self.wd, mock_env,
                json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": tool_name, "tool_input": tool_input}),
            )
            self.assertEqual(rp.returncode, 0, f"{tool_name}: {rp.stderr}")
            self.assertEqual(len(self._read_logs(log_path)), 1, f"{tool_name} must reach base")

    def test_tool_details_subagent_symlink_and_wake_refusal(self):
        env, log_path = self._mock_env({"ack": False, "reply": {"kind": "nothing"}})
        # 1. Read full vs partial range via tool_response.file & offset/limit
        for payload, want_reads, want_ranges in (
            (
                {"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Read", "tool_input": {"file_path": "a.rs"}, "tool_response": {"file": {"startLine": 1, "numLines": 20, "totalLines": 20}}},
                ["a.rs"], [],
            ),
            (
                {"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Read", "tool_input": {"file_path": "a.rs", "offset": 10, "limit": 5}, "tool_response": {"file": {"startLine": 10, "numLines": 5, "totalLines": 40}}},
                [], [{"path": "a.rs", "start": 10, "end": 14}],
            ),
        ):
            if log_path.exists():
                log_path.unlink()
            r = run_cmd([str(ADAPTER), "hook", "PostToolUse"], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, r.stderr)
            t = self._read_logs(log_path)[0]["frames"][0]["event"]["tool"]
            self.assertEqual(t["reads"], want_reads)
            self.assertEqual(t["read_ranges"], want_ranges)
            self.assertEqual(t["writes"], [])

        # 2. Bash foreground_hold, exit_code, backgroundTaskId, and non-bool run_in_background rejection
        log_path.unlink()
        r_bash = run_cmd(
            [str(ADAPTER), "hook", "PreToolUse"], self.wd, env,
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_input": {"command": "cargo test"}}),
        )
        self.assertEqual(r_bash.returncode, 0, r_bash.stderr)
        req_bash = self._read_logs(log_path)[0]["frames"][0]
        self.assertTrue(req_bash["foreground_hold"])
        self.assertEqual(req_bash["event"]["tool"]["command"], "cargo test")

        log_path.unlink()
        r_bg = run_cmd(
            [str(ADAPTER), "hook", "PostToolUse"], self.wd, env,
            json.dumps({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_input": {"command": "sleep 9"}, "tool_response": {"backgroundTaskId": "bg-7"}}),
        )
        self.assertEqual(r_bg.returncode, 0, r_bg.stderr)
        t_bg = self._read_logs(log_path)[0]["frames"][0]["event"]["tool"]
        self.assertIs(t_bg["background"], True)
        self.assertIsNone(t_bg["ok"])

        r_bad_bg = run_cmd(
            [str(ADAPTER), "hook", "PreToolUse"], self.wd, env,
            json.dumps({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Read", "tool_input": {"file_path": "a.rs", "run_in_background": "true"}}),
        )
        self.assertNotEqual(r_bad_bg.returncode, 0)

        # 3. SubagentStop requires agent_id (matching built-in Claude); with background_tasks omits end moment
        log_path.unlink()
        rs_missing = run_cmd(
            [str(ADAPTER), "hook", "SubagentStop"], self.wd, env,
            json.dumps({"hook_event_name": "SubagentStop", "session_id": "s1", "cwd": str(self.wd)}),
        )
        self.assertNotEqual(rs_missing.returncode, 0)
        for payload, want_end in (
            ({"hook_event_name": "SubagentStop", "session_id": "s1", "cwd": str(self.wd), "agent_id": "sub-1"}, True),
            ({"hook_event_name": "SubagentStop", "session_id": "s1", "cwd": str(self.wd), "agent_id": "sub-2", "background_tasks": [{"id": "t1"}]}, False),
        ):
            if log_path.exists():
                log_path.unlink()
            rs = run_cmd([str(ADAPTER), "hook", "SubagentStop"], self.wd, env, json.dumps(payload))
            self.assertEqual(rs.returncode, 0, rs.stderr)
            sa = self._read_logs(log_path)[0]["frames"][0]["event"]["subagent"]
            self.assertIsNotNone(sa)
            self.assertEqual(sa.get("moment") == "end", want_end)

        # 4. Symlink path is preserved verbatim when calling `aigit-agent host hook`
        if os.name == "posix":
            sym = self.tmp / "current-claude-code"
            os.symlink(str(ADAPTER), str(sym))
            log_path.unlink()
            r_sym = run_cmd(
                [str(sym), "hook", "SessionStart"], self.wd, env,
                json.dumps({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd)}),
            )
            self.assertEqual(r_sym.returncode, 0, r_sym.stderr)
            self.assertEqual(self._read_logs(log_path)[0]["argv"], ["host", "hook", "claude-code", str(sym)])

        # 5. Wake returns explicit failed outcome for v1 and rejects wrong version/id
        w_ok = run_cmd(
            [str(ADAPTER), "wake"], self.wd, env,
            json.dumps({"version": 1, "id": "claude-code", "session": "s1", "dir": str(self.wd), "address": None, "text": "hi"}),
        )
        self.assertEqual(w_ok.returncode, 0)
        self.assertEqual(json.loads(w_ok.stdout)["outcome"], "failed")
        w_bad = run_cmd(
            [str(ADAPTER), "wake"], self.wd, env,
            json.dumps({"version": 2, "id": "claude-code", "session": "s1", "dir": str(self.wd), "address": None, "text": "hi"}),
        )
        self.assertNotEqual(w_bad.returncode, 0)


if __name__ == "__main__":
    unittest.main()
