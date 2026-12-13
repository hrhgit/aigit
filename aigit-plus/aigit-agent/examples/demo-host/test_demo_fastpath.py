#!/usr/bin/env python3
"""Focused fastpath, anomalous-fact, unknown-value, and reply-safety tests
for `aigit-agent-demo`.

Verifies:
  1. Ordinary `before_tool` (`edit`, `read`, `search`) short-circuits with 0
     extra `aigit-agent`/`aigit`/`git` launches (verified via trap/count shims).
  2. Anomalous `before_tool` facts (non-bool `0`/`"true"`/`"yes"`, conflicting
     background keys, `arguments`, conflicting `tool_name`/`name`, conflicting
     or invalid `hook`/`event`, `task_id`) never falsely short-circuit or drop
     holds / whole-file overwrite protection.
  3. Unknown values (`background`, `ok`, partial `read` ranges, missing write
     paths) stay unknown (`null`/unclaimed) instead of being blindly guessed.
  4. Anomalous base replies (unknown/malformed/blank/disallowed reply with or
     without `ack`, non-bool `ack`, broken stdout pipe) never falsely confirm
     `written: true` and preserve tracked notes/todos.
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

from test_demo_host import ADAPTER, MOCK_AGENT_SCRIPT, make_env, run_cmd


def write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class DemoFastpathAndSafetyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-fastpath-test-"))
        self.home = self.tmp / "home"
        self.wd = self.tmp / "wd"
        self.home.mkdir()
        self.wd.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _setup_mock(self, cfg: dict) -> tuple[dict, Path]:
        mock_bin = self.tmp / "mock-aigit-agent"
        log_path = self.tmp / "mock-agent.jsonl"
        cfg_path = self.tmp / "mock-agent-cfg.json"
        if log_path.exists():
            log_path.unlink()
        write_exec(mock_bin, MOCK_AGENT_SCRIPT)
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_AGENT_LOG": str(log_path),
            "MOCK_AGENT_CFG": str(cfg_path),
        })
        return env, log_path

    def _read_logs(self, log_path: Path) -> list[dict]:
        if not log_path.exists():
            return []
        return [json.loads(ln) for ln in log_path.read_text(encoding="utf-8").splitlines() if ln.strip()]

    def _make_trap_env(self) -> tuple[dict, Path]:
        trap_dir = self.tmp / "traps"
        trap_dir.mkdir(exist_ok=True)
        trap_log = self.tmp / "trapped.log"
        if trap_log.exists():
            trap_log.unlink()
        for name in ("aigit-agent", "aigit", "git"):
            write_exec(
                trap_dir / name,
                "#!/bin/sh\n"
                f'printf "%s\\n" {name} >> "$DEMO_TRAP_LOG"\n'
                f'printf "unexpected {name} launch\\n" >&2\n'
                "exit 97\n",
            )
        env = make_env(self.home, {
            "PATH": f"{trap_dir}{os.pathsep}{os.environ.get('PATH', '')}",
            "AIGIT_AGENT_BIN": str(trap_dir / "aigit-agent"),
            "AIGIT_EXE": str(trap_dir / "aigit"),
            "DEMO_TRAP_LOG": str(trap_log),
        })
        return env, trap_log

    def test_ordinary_before_tool_zero_extra_processes(self):
        env, trap_log = self._make_trap_env()
        big_body = ("x" * 16384) + ' "shell" "write" "run_in_background": true '
        cases = [
            (["before_tool"], {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "tool_input": {"path": "src/a.txt", "content": big_body}}),
            (["before_tool"], {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "read", "tool_input": {"path": "src/a.txt"}}),
            (["before_tool"], {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "search", "tool_input": {"path": "src", "background": False}}),
            ([], {"hook": "before_tool", "event": "before_tool", "name": "edit", "tool_name": "edit", "background": False, "tool_input": {"path": "src/a.txt", "run_in_background": False}}),
            (["before_tool"], {"tool_name": "read", "tool_input": None}),
            (["before_tool"], {"tool_name": "edit", "arguments": {"path": "src/a.txt"}}),
        ]
        for extra_args, payload in cases:
            r = run_cmd([str(ADAPTER), "hook", *extra_args], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"payload={payload}\nstderr={r.stderr}")
            self.assertEqual(r.stdout, "")
            self.assertEqual(r.stderr, "")
        trapped = trap_log.read_text(encoding="utf-8").splitlines() if trap_log.exists() else []
        self.assertEqual(trapped, [], f"expected 0 extra base/aigit/git launches, got {trapped}")

    def test_anomalous_background_never_short_circuits_or_guesses_false(self):
        env, log_path = self._setup_mock({"ack": False, "reply": {"kind": "nothing"}})
        cases = [
            ("int-zero-arg", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "tool_input": {"path": "a.txt", "run_in_background": 0}}, None),
            ("float-zero-top", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "background": 0.0, "tool_input": {"path": "a.txt"}}, None),
            ("string-true", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "tool_input": {"path": "a.txt", "run_in_background": "true"}}, None),
            ("int-one", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "background": 1, "tool_input": {"path": "a.txt"}}, None),
            ("conflict-false-and-true", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "background": True, "tool_input": {"path": "a.txt", "run_in_background": False}}, True),
            ("conflict-in-args", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "tool_input": {"path": "a.txt", "run_in_background": False, "background": True}}, True),
            ("conflict-false-and-str", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "background": "yes", "tool_input": {"path": "a.txt", "run_in_background": False}}, None),
            ("arguments-bg-true", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "arguments": {"path": "a.txt", "run_in_background": True}}, True),
            ("arguments-malformed", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "arguments": "not-a-dict"}, None),
            ("tool-input-malformed", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "background": False, "tool_input": ["bad"]}, None),
            ("task-id-present", {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "task_id": "task-7", "tool_input": {"path": "a.txt"}}, None),
        ]
        for label, payload, expected_bg in cases:
            if log_path.exists():
                log_path.unlink()
            r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"{label}: {r.stderr}")
            logs = self._read_logs(log_path)
            self.assertEqual(len(logs), 1, f"{label}: must reach base, got {len(logs)} calls")
            tool = logs[0]["lines"][0]["event"]["tool"]
            self.assertIs(tool["background"], expected_bg, f"{label}: got background={tool['background']!r}")

    def test_anomalous_tool_name_and_whole_file_paths_keep_protection(self):
        env, log_path = self._setup_mock({"ack": False, "reply": {"kind": "nothing"}})

        # 1. Conflicting tool_name="edit" + name="write" must NOT short-circuit and must carry whole_file_writes.
        ev1 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "name": "write", "tool_input": {"path": "src/a.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev1))
        self.assertEqual(r.returncode, 0, r.stderr)
        logs = self._read_logs(log_path)
        self.assertEqual(len(logs), 1, "conflicting edit/write must reach base")
        req1 = logs[0]["lines"][0]
        self.assertEqual(req1["event"]["tool"]["whole_file_writes"], ["src/a.txt"])
        self.assertIsNone(req1["event"]["tool"]["background"])
        self.assertIsNone(req1["event"]["tool"]["writes"])

        # 2. Conflicting tool_name="edit" + name="shell" must keep foreground_hold and command.
        log_path.unlink()
        ev2 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "name": "shell", "tool_input": {"command": "pytest"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev2))
        self.assertEqual(r.returncode, 0, r.stderr)
        req2 = self._read_logs(log_path)[0]["lines"][0]
        self.assertTrue(req2["foreground_hold"])
        self.assertEqual(req2["event"]["tool"]["command"], "pytest")
        self.assertIsNone(req2["event"]["tool"]["background"])

        # 3. Malformed tool_name with valid fallback name="edit" must NOT short-circuit.
        log_path.unlink()
        ev3 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": 123, "name": "edit", "tool_input": {"path": "src/a.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev3))
        self.assertEqual(r.returncode, 0, r.stderr)
        req3 = self._read_logs(log_path)[0]["lines"][0]
        self.assertIsNone(req3["event"]["tool"]["background"])
        self.assertIsNone(req3["event"]["tool"]["writes"])

        # 4. Normal write with valid path(s) sends background=False (no spurious async hold),
        # preserves both path and file_path, and works with `arguments`.
        log_path.unlink()
        ev4 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "write", "tool_input": {"path": "src/a.txt", "file_path": "src/b.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev4))
        self.assertEqual(r.returncode, 0, r.stderr)
        req4 = self._read_logs(log_path)[0]["lines"][0]
        self.assertEqual(req4["event"]["tool"]["whole_file_writes"], ["src/a.txt", "src/b.txt"])
        self.assertIs(req4["event"]["tool"]["background"], False)

        log_path.unlink()
        ev5 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "write", "arguments": {"path": "src/c.txt"}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev5))
        self.assertEqual(r.returncode, 0, r.stderr)
        req5 = self._read_logs(log_path)[0]["lines"][0]
        self.assertEqual(req5["event"]["tool"]["whole_file_writes"], ["src/c.txt"])
        self.assertIs(req5["event"]["tool"]["background"], False)

        # 5. Write missing path keeps background=None and writes=None (conservative hold).
        log_path.unlink()
        ev6 = {"hook": "before_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "write", "tool_input": {}}
        r = run_cmd([str(ADAPTER), "hook", "before_tool"], self.wd, env, json.dumps(ev6))
        self.assertEqual(r.returncode, 0, r.stderr)
        req6 = self._read_logs(log_path)[0]["lines"][0]
        self.assertEqual(req6["event"]["tool"]["whole_file_writes"], [])
        self.assertIsNone(req6["event"]["tool"]["writes"])
        self.assertIsNone(req6["event"]["tool"]["background"])

    def test_invalid_or_conflicting_hook_fields_fail_without_short_circuit(self):
        env, trap_log = self._make_trap_env()
        bad_cases = [
            (["before_tool"], {"hook": "before_tool", "event": "after_tool", "tool_name": "edit", "tool_input": {"path": "a.txt"}}, 2),
            ([], {"hook": "before_tool", "event": "after_tool", "tool_name": "edit", "tool_input": {"path": "a.txt"}}, 2),
            (["before_tool"], {"hook": "", "tool_name": "edit", "tool_input": {"path": "a.txt"}}, 1),
            (["before_tool"], {"hook": 123, "tool_name": "edit", "tool_input": {"path": "a.txt"}}, 1),
            (["before_tool"], {"event": "   ", "tool_name": "edit", "tool_input": {"path": "a.txt"}}, 1),
        ]
        for extra_args, payload, expected_code in bad_cases:
            r = run_cmd([str(ADAPTER), "hook", *extra_args], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, expected_code, f"payload={payload}\nstderr={r.stderr}")
            self.assertEqual(r.stdout, "")
            self.assertTrue(r.stderr.strip())
        trapped = trap_log.read_text(encoding="utf-8").splitlines() if trap_log.exists() else []
        self.assertEqual(trapped, [])

    def test_after_tool_unknown_values_are_not_blindly_guessed(self):
        env, log_path = self._setup_mock({"ack": False, "reply": {"kind": "nothing"}})
        events = [
            # Missing ok/is_error -> ok must be None (not True).
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "read", "tool_input": {"path": "src/a.txt"}},
            # Non-bool ok -> ok must be None.
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "shell", "tool_input": {"command": "pytest"}, "ok": "yes"},
            # Conflicting ok=True and is_error=True -> ok must be None.
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "read", "tool_input": {"path": "src/a.txt"}, "ok": True, "is_error": True},
            # Partial read missing end_line -> must NOT fall back to whole-file reads.
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "read", "tool_input": {"path": "src/a.txt", "start_line": 10}, "ok": True},
            # Mixed start_line/end_line with offset -> must NOT claim exact range or whole read.
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "read", "tool_input": {"path": "src/a.txt", "start_line": 1, "end_line": 5, "offset": 2}, "ok": True},
            # Non-bool background on after_tool -> background must be None (not False).
            {"hook": "after_tool", "session": "s1", "cwd": str(self.wd), "tool_name": "edit", "tool_input": {"path": "src/a.txt", "background": "yes"}, "ok": True},
            # Structured non-empty error object on turn_end -> outcome must be failed.
            {"hook": "turn_end", "session": "s1", "cwd": str(self.wd), "outcome": "normal", "error": {"code": 500}},
        ]
        for ev in events:
            r = run_cmd([str(ADAPTER), "hook"], self.wd, env, json.dumps(ev))
            self.assertEqual(r.returncode, 0, r.stderr)
        logs = self._read_logs(log_path)
        self.assertEqual(len(logs), 7)
        self.assertIsNone(logs[0]["lines"][0]["event"]["tool"]["ok"])
        self.assertIsNone(logs[1]["lines"][0]["event"]["tool"]["ok"])
        self.assertIsNone(logs[2]["lines"][0]["event"]["tool"]["ok"])
        self.assertEqual(logs[3]["lines"][0]["event"]["tool"]["reads"], [])
        self.assertEqual(logs[3]["lines"][0]["event"]["tool"]["read_ranges"], [])
        self.assertEqual(logs[3]["lines"][0]["event"]["tool"]["looks"], ["src/a.txt"])
        self.assertEqual(logs[4]["lines"][0]["event"]["tool"]["reads"], [])
        self.assertEqual(logs[4]["lines"][0]["event"]["tool"]["read_ranges"], [])
        self.assertIsNone(logs[5]["lines"][0]["event"]["tool"]["background"])
        self.assertEqual(logs[6]["lines"][0]["event"]["turn_end"]["outcome"], "failed")

    def test_anomalous_base_replies_preserve_ack_and_reject_invalid_frames(self):
        turn_ev = {"hook": "turn_end", "session": "s1", "cwd": str(self.wd), "outcome": "normal", "background": False, "can_continue": True}
        nodeliv_ev = {"hook": "turn_end_final", "session": "s1", "cwd": str(self.wd), "outcome": "normal", "background": False}

        # 1. ack=True with unrenderable / unknown / empty / disallowed reply must NEVER send written=True.
        preserve_cases = [
            ("unknown-kind", turn_ev, {"ack": True, "reply": {"kind": "future_kind", "text": "keep"}}),
            ("blank-reason", turn_ev, {"ack": True, "reply": {"kind": "continue", "reason": "   "}}),
            ("missing-reason", turn_ev, {"ack": True, "reply": {"kind": "continue"}}),
            ("non-str-reason", turn_ev, {"ack": True, "reply": {"kind": "continue", "reason": 42}}),
            ("ack-on-nothing", turn_ev, {"ack": True, "reply": {"kind": "nothing"}}),
            ("non-dict-reply", turn_ev, {"ack": True, "reply": "oops"}),
            ("disallowed-reply-kind", nodeliv_ev, {"ack": True, "reply": {"kind": "continue", "reason": "must keep"}}),
        ]
        for label, ev, cfg in preserve_cases:
            env, log_path = self._setup_mock(cfg)
            r = run_cmd([str(ADAPTER), "hook"], self.wd, env, json.dumps(ev))
            self.assertNotEqual(r.returncode, 0, f"{label}: expected failure")
            self.assertEqual(r.stdout, "", f"{label}: must not emit broken native output")
            self.assertTrue(r.stderr.strip(), f"{label}: expected diagnostic on stderr")
            logs = self._read_logs(log_path)
            self.assertEqual(len(logs), 1, label)
            self.assertTrue(logs[0].get("todo_preserved"), f"{label}: todo MUST be preserved: {logs[0]}")
            if len(logs[0]["lines"]) >= 2:
                self.assertEqual(logs[0]["lines"][1], {"version": 1, "written": False}, label)

        # 2. ack=False with malformed/unknown reply must fail cleanly (not silent exit 0).
        for label, cfg in [
            ("unknown-kind-no-ack", {"ack": False, "reply": {"kind": "mystery", "text": "x"}}),
            ("bad-field-no-ack", {"ack": False, "reply": {"kind": "deny", "reason": ["bad"]}}),
            ("non-dict-no-ack", {"ack": False, "reply": None}),
        ]:
            env, _ = self._setup_mock(cfg)
            r = run_cmd([str(ADAPTER), "hook"], self.wd, env, json.dumps(turn_ev))
            self.assertNotEqual(r.returncode, 0, f"{label}: expected non-zero exit")
            self.assertEqual(r.stdout, "", label)

        # 3. ack=False with valid reply disallowed by hook capabilities stays quiet and exits 0.
        env, _ = self._setup_mock({"ack": False, "reply": {"kind": "context", "text": "hi"}})
        r = run_cmd([str(ADAPTER), "hook"], self.wd, env, json.dumps(nodeliv_ev))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "")

        # 4. Non-bool ack in base frame is rejected without writing stdout.
        bad_ack_bin = self.tmp / "bad-ack-agent"
        write_exec(
            bad_ack_bin,
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "sys.stdin.readline()\n"
            'sys.stdout.write(json.dumps({"version": 1, "ok": True, "reply": {"kind": "continue", "reason": "x"}, "ack": "true"}) + "\\n")\n'
            "sys.stdout.flush()\n",
        )
        env_bad = make_env(self.home, {"AIGIT_AGENT_BIN": str(bad_ack_bin)})
        r = run_cmd([str(ADAPTER), "hook"], self.wd, env_bad, json.dumps(turn_ev))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(r.stdout, "")

        # 5. Legitimate confirmed=False (concurrent replacement) writes reply and exits 0,
        # while malformed second frame (non-bool confirmed) fails cleanly.
        for label, resp2_obj, want_ok in [
            ("confirmed-false", {"version": 1, "ok": True, "confirmed": False}, True),
            ("confirmed-non-bool", {"version": 1, "ok": True, "confirmed": "yes"}, False),
        ]:
            resp2_bin = self.tmp / f"resp2-{label}"
            write_exec(
                resp2_bin,
                "#!/usr/bin/env python3\n"
                "import json, sys\n"
                "sys.stdin.readline()\n"
                'sys.stdout.write(json.dumps({"version": 1, "ok": True, "reply": {"kind": "continue", "reason": "go"}, "ack": True}) + "\\n")\n'
                "sys.stdout.flush()\n"
                "sys.stdin.readline()\n"
                f"sys.stdout.write(json.dumps({resp2_obj!r}) + '\\n')\n"
                "sys.stdout.flush()\n",
            )
            r = run_cmd([str(ADAPTER), "hook"], self.wd, make_env(self.home, {"AIGIT_AGENT_BIN": str(resp2_bin)}), json.dumps(turn_ev))
            if want_ok:
                self.assertEqual(r.returncode, 0, f"{label}: {r.stderr}")
                self.assertEqual(json.loads(r.stdout), {"action": "continue", "reason": "go"})
            else:
                self.assertNotEqual(r.returncode, 0, f"{label}: expected failure")

    def test_broken_stdout_pipe_with_ack_preserves_todo(self):
        env, log_path = self._setup_mock({"ack": True, "reply": {"kind": "continue", "reason": "fix todo"}})
        turn_ev = {"hook": "turn_end", "session": "s1", "cwd": str(self.wd), "outcome": "normal", "background": False, "can_continue": True}
        r_fd, w_fd = os.pipe()
        os.close(r_fd)
        try:
            proc = subprocess.Popen(
                [str(ADAPTER), "hook", "turn_end"], cwd=str(self.wd), env=env,
                stdin=subprocess.PIPE, stdout=w_fd, stderr=subprocess.PIPE,
                text=True, encoding="utf-8",
            )
        finally:
            os.close(w_fd)
        _, stderr = proc.communicate(json.dumps(turn_ev), timeout=20)
        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(stderr.strip())
        logs = self._read_logs(log_path)
        self.assertEqual(len(logs), 1)
        self.assertTrue(logs[0].get("todo_preserved"), f"broken stdout must preserve todo: {logs[0]}")


if __name__ == "__main__":
    unittest.main()
