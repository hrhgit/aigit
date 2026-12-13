#!/usr/bin/env python3
"""Static replay & fact-extraction parity tests for `aigit-agent-claude-code`.

Compares external `claude-host` v1 wire facts against built-in Claude native
payloads across:
  - Regular Bash / PowerShell / Monitor / MCP tools (and unrelated input keys)
  - Edit / MultiEdit (single-file & multi-file `edits`) / Write / NotebookEdit
  - Read (full, truncated `tool_response.file`, `offset`/`limit`, `pages`, bounds)
  - Failure hooks (`PostToolUseFailure`, `PostToolUse` errors, `StopFailure`, failed `Stop`)
  - Background tasks (`run_in_background`, `backgroundTaskId` -> `task_id`,
    `backgroundedByUser`, `timedOutAfterMs`, `async_launched`, `background_tasks`,
    `SubagentStop` validation, and `PreToolUse` short-circuit parity)
"""

import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path

from test_claude_host import ADAPTER, MOCK_AGENT, make_env, run_cmd, write_exec


class ClaudeFactsReplayTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-facts-"))
        self.home = self.tmp / "home"
        self.wd = self.tmp / "wd"
        self.home.mkdir()
        self.wd.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _mock_env(self, cfg: dict | None = None) -> tuple[dict, Path]:
        mock_bin = self.tmp / "mock-aigit-agent"
        cfg_path = self.tmp / "mock-cfg.json"
        log_path = self.tmp / "mock-log.jsonl"
        if log_path.exists():
            log_path.unlink()
        write_exec(mock_bin, MOCK_AGENT)
        cfg_path.write_text(json.dumps(cfg or {"ack": False, "reply": {"kind": "nothing"}}), encoding="utf-8")
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "MOCK_CFG": str(cfg_path),
            "MOCK_LOG": str(log_path),
        })
        return env, log_path

    def _send_raw(self, cli_hook: str | None, payload: dict) -> tuple[int, str, dict | None]:
        env, log_path = self._mock_env()
        cmd = [str(ADAPTER), "hook"] + ([cli_hook] if cli_hook is not None else [])
        res = run_cmd(cmd, self.wd, env, json.dumps(payload))
        if not log_path.exists():
            return res.returncode, res.stderr, None
        rows = [json.loads(ln) for ln in log_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return res.returncode, res.stderr, rows[0]["frames"][0] if rows else None

    def _send(self, hook: str, payload: dict) -> tuple[int, str, dict | None]:
        full = {"hook_event_name": hook, "session_id": "s-facts", "cwd": str(self.wd), **payload}
        return self._send_raw(hook, full)

    def _expect_frame(self, hook: str, payload: dict) -> dict:
        code, stderr, frame = self._send(hook, payload)
        self.assertEqual(code, 0, f"{hook} failed: {stderr}")
        self.assertIsNotNone(frame, f"{hook} unexpectedly short-circuited")
        assert frame is not None
        return frame

    def test_unrelated_tool_input_fields_do_not_break_bash_edit_read_or_mcp(self):
        # Built-in Claude only validates tool_input keys used by each tool.
        cases = [
            ("PostToolUse", {
                "tool_name": "Bash",
                "tool_input": {"command": "pytest -q", "path": 123, "file_path": ["ignored"]},
                "tool_response": {"stdout": "1 passed", "stderr": "", "interrupted": False, "backgroundTaskId": None},
            }, {"command": "pytest -q", "writes": None, "ok": True, "background": False}),
            ("PostToolUse", {
                "tool_name": "mcp__exec__run",
                "tool_input": {"command": ["pytest", "-q"], "path": ["a.rs", "b.rs"]},
                "tool_response": "ok",
            }, {"command": None, "writes": None, "ok": True, "background": False}),
            ("PostToolUse", {
                "tool_name": "Edit",
                "tool_input": {"file_path": "src/a.rs", "command": 99, "path": {"nested": True}},
                "tool_response": {"filePath": "src/a.rs"},
            }, {"command": None, "writes": ["src/a.rs"], "ok": True, "background": False}),
            ("PostToolUse", {
                "tool_name": "Read",
                "tool_input": {"file_path": "src/a.rs", "notebook_path": 42, "command": ["x"]},
                "tool_response": {"file": {"startLine": 1, "numLines": 5, "totalLines": 5}},
            }, {"reads": ["src/a.rs"], "looks": ["src/a.rs"], "writes": [], "ok": True}),
            ("PostToolUse", {
                "tool_name": "NotebookEdit",
                "tool_input": {"notebook_path": "exp.ipynb", "file_path": 123},
                "tool_response": {"ok": True},
            }, {"writes": ["exp.ipynb"], "ok": True}),
        ]
        for hook, payload, want in cases:
            t = self._expect_frame(hook, payload)["event"]["tool"]
            for key, expected in want.items():
                self.assertEqual(t[key], expected, f"{payload['tool_name']} field {key}: got {t}")

    def test_edit_multiedit_write_and_notebook_edit_facts(self):
        # 1. Single-file native MultiEdit (control)
        pre_me = self._expect_frame("PreToolUse", {
            "tool_name": "MultiEdit", "tool_use_id": "tu-me-1",
            "tool_input": {"file_path": "src/a.rs", "edits": [{"old_string": "x", "new_string": "y"}]},
        })
        self.assertTrue(pre_me["foreground_hold"])
        self.assertEqual(pre_me["event"]["tool"]["writes"], ["src/a.rs"])
        self.assertEqual(pre_me["event"]["tool"]["whole_file_writes"], [])

        # 2. Multi-file MultiEdit with paths inside `edits[]` (deduped in order)
        post_me = self._expect_frame("PostToolUse", {
            "tool_name": "MultiEdit", "tool_use_id": "tu-me-2",
            "tool_input": {
                "edits": [
                    {"file_path": "src/a.rs", "old_string": "1", "new_string": "2"},
                    {"file_path": "src/b.rs", "old_string": "3", "new_string": "4"},
                    {"file_path": "src/a.rs", "old_string": "5", "new_string": "6"},
                ],
            },
            "tool_response": {"ok": True},
        })
        self.assertEqual(post_me["event"]["tool"]["writes"], ["src/a.rs", "src/b.rs"])
        self.assertEqual(post_me["event"]["tool"]["whole_file_writes"], [])
        self.assertIs(post_me["event"]["tool"]["ok"], True)

        # 3. Mixed top-level file_path + edits[].path, and empty MultiEdit -> None
        mixed_me = self._expect_frame("PostToolUse", {
            "tool_name": "MultiEdit",
            "tool_input": {"file_path": "src/a.rs", "edits": [{"path": "src/c.rs"}]},
            "tool_response": {"ok": True},
        })
        self.assertEqual(mixed_me["event"]["tool"]["writes"], ["src/a.rs", "src/c.rs"])

        empty_me = self._expect_frame("PostToolUse", {
            "tool_name": "MultiEdit",
            "tool_input": {"edits": [{"old_string": "a", "new_string": "b"}]},
            "tool_response": {"ok": True},
        })
        self.assertIsNone(empty_me["event"]["tool"]["writes"])

        # 4. Write sets whole_file_writes without foreground_hold; Edit without file_path -> None
        pre_w = self._expect_frame("PreToolUse", {
            "tool_name": "Write", "tool_use_id": "tu-w1",
            "tool_input": {"file_path": "src/lib.rs", "content": "pub fn hi() {}\n"},
        })
        self.assertFalse(pre_w["foreground_hold"])
        self.assertEqual(pre_w["event"]["tool"]["writes"], ["src/lib.rs"])
        self.assertEqual(pre_w["event"]["tool"]["whole_file_writes"], ["src/lib.rs"])

        empty_edit = self._expect_frame("PostToolUse", {
            "tool_name": "Edit", "tool_input": {}, "tool_response": {"ok": True},
        })
        self.assertIsNone(empty_edit["event"]["tool"]["writes"])

    def test_read_full_truncated_partial_pages_empty_and_bounds(self):
        cases = [
            # Default Read truncated by Claude (no offset/limit, but numLines < totalLines)
            (
                {"file_path": "big.rs"},
                {"type": "text", "file": {"filePath": "big.rs", "startLine": 1, "numLines": 2000, "totalLines": 5000}},
                [], [{"path": "big.rs", "start": 1, "end": 2000}],
            ),
            # Requested offset/limit but tool_response.file confirms full file 1..=total
            (
                {"file_path": "small.rs", "offset": 1, "limit": 100},
                {"file": {"startLine": 1, "numLines": 20, "totalLines": 20}},
                ["small.rs"], [],
            ),
            # Empty file (totalLines == 0) -> neither full read nor range
            (
                {"file_path": "empty.rs"},
                {"file": {"startLine": 1, "numLines": 0, "totalLines": 0}},
                [], [],
            ),
            # PDF pages read ignores tool_response.file
            (
                {"file_path": "doc.pdf", "pages": "1-3"},
                {"file": {"startLine": 1, "numLines": 10, "totalLines": 10}},
                [], [],
            ),
            # offset without limit and without tool_response.file -> neither full read nor range
            ({"file_path": "a.rs", "offset": 10}, {"ok": True}, [], []),
            # offset=0, limit=0 -> treated as no range (full read)
            ({"file_path": "a.rs", "offset": 0, "limit": 0}, {"ok": True}, ["a.rs"], []),
            # Fallback range_from_args parity: start_line/end_line when offset is present
            ({"file_path": "a.rs", "offset": 10, "start_line": 10, "end_line": 14}, {"ok": True}, [], [{"path": "a.rs", "start": 10, "end": 14}]),
            # Huge integers beyond Rust usize must not emit out-of-range u64/usize
            ({"file_path": "huge.rs", "offset": 1 << 70, "limit": 1 << 70}, {"ok": True}, [], []),
        ]
        for tool_input, tool_response, want_reads, want_ranges in cases:
            t = self._expect_frame("PostToolUse", {
                "tool_name": "Read", "tool_input": tool_input, "tool_response": tool_response,
            })["event"]["tool"]
            self.assertEqual(t["reads"], want_reads, f"reads mismatch for {tool_input}: {t}")
            self.assertEqual(t["read_ranges"], want_ranges, f"ranges mismatch for {tool_input}: {t}")
            self.assertEqual(t["looks"], [tool_input["file_path"]])
            self.assertEqual(t["writes"], [])

    def test_bash_and_tool_failures_including_failed_background_launch(self):
        # 1. Foreground Bash outcomes (success, interrupted, exit_code, metadata, unknown {}, string error)
        bash_cases = [
            ({"stdout": "ok", "stderr": "", "interrupted": False, "backgroundTaskId": None}, True, False, None),
            ({"stdout": "", "stderr": "", "interrupted": True}, False, False, None),
            ({"exit_code": 0}, True, False, None),
            ({"metadata": {"exit_code": 1}}, False, False, None),
            ({}, None, False, None),
            ("Exit code 1", False, False, None),
            # Blank/whitespace/false backgroundTaskId must not misclassify as background
            ({"stdout": "ok", "interrupted": False, "backgroundTaskId": "   "}, True, False, None),
            ({"stdout": "ok", "interrupted": False, "backgroundTaskId": False}, True, False, None),
        ]
        for resp, want_ok, want_bg, want_tid in bash_cases:
            t = self._expect_frame("PostToolUse", {
                "tool_name": "Bash", "tool_input": {"command": "cargo test"}, "tool_response": resp,
            })["event"]["tool"]
            self.assertEqual((t["ok"], t["background"], t.get("task_id")), (want_ok, want_bg, want_tid), f"resp={resp!r}: {t}")

        # 2. Failed background launch (run_in_background=True / Monitor) WITHOUT bg launch markers -> ok=False, background=False
        for name, tool_input, resp in (
            ("Bash", {"command": "badcmd", "run_in_background": True}, {"is_error": True}),
            ("Bash", {"command": "badcmd", "run_in_background": True}, {"exit_code": 1}),
            ("Bash", {"command": "badcmd", "run_in_background": True}, {"interrupted": True}),
            ("Bash", {"command": "badcmd", "run_in_background": True}, "Exit code 127"),
            ("Monitor", {"command": "tail -f missing.log"}, {"is_error": True}),
            ("Monitor", {"command": "tail -f missing.log"}, "Error: failed to start"),
        ):
            t = self._expect_frame("PostToolUse", {
                "tool_name": name, "tool_input": tool_input, "tool_response": resp,
            })["event"]["tool"]
            self.assertEqual((t["ok"], t["background"], t.get("task_id")), (False, False, None), f"failed bg {name}/{resp!r}: {t}")

        # 3. Control: valid background launches stay background=True, ok=None (and carry backgroundTaskId as task_id)
        for name, tool_input, resp, want_tid in (
            ("Bash", {"command": "cargo test"}, {"stdout": "running", "interrupted": False, "backgroundTaskId": "bg-42", "timedOutAfterMs": 120000}, "bg-42"),
            ("Bash", {"command": "sleep 9", "run_in_background": True}, {"stdout": "", "stderr": "", "interrupted": False}, None),
            ("Bash", {"command": "sleep 9"}, {"stdout": "", "interrupted": True, "backgroundedByUser": True}, None),
            ("Monitor", {"command": "tail -f app.log"}, {"backgroundTaskId": "mon-7"}, "mon-7"),
            ("Agent", {"description": "scan", "prompt": "check"}, {"status": "async_launched", "agentId": "a4d2c8f1"}, None),
            ("Agent", {"description": "scan", "prompt": "check"}, {"status": "remote_launched"}, None),
        ):
            t = self._expect_frame("PostToolUse", {
                "tool_name": name, "tool_input": tool_input, "tool_response": resp,
            })["event"]["tool"]
            self.assertEqual((t["ok"], t["background"], t.get("task_id")), (None, True, want_tid), f"bg {name}/{resp!r}: {t}")

        # 4. Control: foreground Agent completed & PostToolUseFailure with run_in_background=True
        t_agent = self._expect_frame("PostToolUse", {
            "tool_name": "Agent", "tool_input": {"description": "scan", "prompt": "check"},
            "tool_response": {"status": "completed", "agentId": "a4d2c8f1"},
        })["event"]["tool"]
        self.assertEqual((t_agent["ok"], t_agent["background"]), (True, False))

        t_fail = self._expect_frame("PostToolUseFailure", {
            "tool_name": "Bash", "tool_use_id": "tu-fail",
            "tool_input": {"command": "npm test", "run_in_background": True},
            "error": "Exit code 1", "is_interrupt": False,
        })["event"]["tool"]
        self.assertEqual((t_fail["ok"], t_fail["background"], t_fail.get("task_id")), (False, False, None))

    def test_pre_tool_use_short_circuit_parity_and_turn_end_edge_cases(self):
        # 1. Foreground Agent / Skill / MCP / Edit with non-Claude `background` key short-circuit (0 base procs)
        for name, tool_input in (
            ("Agent", {"description": "scan", "prompt": "check", "run_in_background": False}),
            ("Skill", {"skill": "review"}),
            ("mcp__db__query", {"sql": "SELECT 1", "background": True}),
            ("Edit", {"file_path": "src/a.rs", "background": True}),
        ):
            code, stderr, frame = self._send("PreToolUse", {"tool_name": name, "tool_input": tool_input})
            self.assertEqual(code, 0, f"{name}: {stderr}")
            self.assertIsNone(frame, f"ordinary PreToolUse {name} must short-circuit without spawning base")

        # 2. Control: background Agent, Monitor, MultiEdit, Write, Bash MUST reach base
        for name, tool_input, want_fg, want_bg in (
            ("Agent", {"description": "scan", "run_in_background": True}, False, True),
            ("Monitor", {"command": "tail -f log"}, False, True),
            ("MultiEdit", {"file_path": "a.rs"}, True, False),
            ("Write", {"file_path": "a.rs", "content": "x"}, False, False),
            ("Bash", {"command": "cargo test", "run_in_background": False}, True, False),
            ("Bash", {"command": "cargo test", "run_in_background": True}, False, True),
        ):
            req = self._expect_frame("PreToolUse", {"tool_name": name, "tool_input": tool_input})
            self.assertEqual(req["foreground_hold"], want_fg, f"{name}: {req}")
            self.assertEqual(req["event"]["tool"]["background"], want_bg, f"{name}: {req}")

        # 3. SubagentStop missing agent_id must error cleanly (matching built-in Claude)
        code, stderr, frame = self._send("SubagentStop", {"background_tasks": []})
        self.assertNotEqual(code, 0, "SubagentStop without agent_id must fail")
        self.assertIn("agent_id", stderr)
        self.assertIsNone(frame)

        # 4. Non-string stop_reason / SessionStart source / main-agent agent_type must not abort hook
        req_stop = self._expect_frame("Stop", {"stop_reason": {"nested": "ok"}, "background_tasks": [], "agent_type": 123})
        self.assertEqual(req_stop["event"]["turn_end"], {"outcome": "normal", "background": False, "can_continue": True, "continued": False})
        req_int = self._expect_frame("Stop", {"is_interrupt": True, "background_tasks": []})
        self.assertEqual(req_int["event"]["turn_end"]["outcome"], "failed")
        req_start = self._expect_frame("SessionStart", {"source": {"unexpected": True}})
        self.assertNotIn("session_source", req_start)

    def test_static_session_replay_sequence(self):
        trace = [
            ("SessionStart", {"source": " resume "}),
            ("UserPromptSubmit", {"prompt": "fix bug"}),
            ("PreToolUse", {"tool_name": "Read", "tool_input": {"file_path": "src/a.rs"}}),
            ("PostToolUse", {"tool_name": "Read", "tool_use_id": "t1", "tool_input": {"file_path": "src/a.rs"}, "tool_response": {"file": {"startLine": 1, "numLines": 30, "totalLines": 100}}}),
            ("PreToolUse", {"tool_name": "MultiEdit", "tool_use_id": "t2", "tool_input": {"edits": [{"file_path": "src/a.rs"}, {"file_path": "src/b.rs"}]}}),
            ("PostToolUse", {"tool_name": "MultiEdit", "tool_use_id": "t2", "tool_input": {"edits": [{"file_path": "src/a.rs"}, {"file_path": "src/b.rs"}]}, "tool_response": {"ok": True}}),
            ("PreToolUse", {"tool_name": "Bash", "tool_use_id": "t3", "tool_input": {"command": "cargo test", "run_in_background": True}}),
            ("PostToolUse", {"tool_name": "Bash", "tool_use_id": "t3", "tool_input": {"command": "cargo test", "run_in_background": True}, "tool_response": {"stdout": "running", "interrupted": False, "backgroundTaskId": "bg-1"}}),
            ("Stop", {"stop_hook_active": False, "background_tasks": [{"id": "bg-1", "status": "running"}], "session_crons": [{"id": "c1"}]}),
            ("PostToolUseFailure", {"tool_name": "Bash", "tool_use_id": "t4", "tool_input": {"command": "cargo test"}, "error": "Exit code 101", "is_interrupt": False}),
            ("Stop", {"stop_hook_active": False, "background_tasks": [], "session_crons": [{"id": "c1"}]}),
            ("SubagentStop", {"agent_id": "sub-1", "agent_type": "reviewer", "background_tasks": []}),
            ("SessionEnd", {}),
        ]
        frames: list[tuple[str, dict | None]] = []
        for hook, payload in trace:
            code, stderr, frame = self._send(hook, payload)
            self.assertEqual(code, 0, f"replay {hook}: {stderr}")
            frames.append((hook, frame))

        self.assertEqual(frames[0][1]["session_source"], "resume")
        self.assertIsNone(frames[2][1], "PreToolUse Read must short-circuit")
        self.assertEqual(frames[3][1]["event"]["tool"]["read_ranges"], [{"path": "src/a.rs", "start": 1, "end": 30}])
        self.assertEqual(frames[4][1]["event"]["tool"]["writes"], ["src/a.rs", "src/b.rs"])
        self.assertTrue(frames[4][1]["foreground_hold"])
        self.assertEqual(frames[5][1]["event"]["tool"]["writes"], ["src/a.rs", "src/b.rs"])
        self.assertTrue(frames[6][1]["event"]["tool"]["background"])
        self.assertFalse(frames[6][1]["foreground_hold"])
        self.assertEqual((frames[7][1]["event"]["tool"]["background"], frames[7][1]["event"]["tool"]["task_id"], frames[7][1]["event"]["tool"]["ok"]), (True, "bg-1", None))
        self.assertEqual(frames[8][1]["event"]["turn_end"]["background"], True)
        self.assertEqual((frames[9][1]["event"]["tool"]["ok"], frames[9][1]["event"]["tool"]["background"]), (False, False))
        self.assertEqual(frames[10][1]["event"]["turn_end"]["background"], False)
        self.assertEqual(frames[11][1]["event"]["subagent"], {"id": "sub-1", "kind": "reviewer", "parent": None, "parent_is_root": False, "moment": "end"})
        self.assertEqual(frames[12][1]["event"]["moment"], "session_end")

    def test_recorded_kiface_b_bg_commit_fixture_replay(self):
        fixture = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "kiface_b_bg_commit.jsonl"
        self.assertTrue(fixture.is_file(), f"missing recorded Claude fixture: {fixture}")
        rows = [
            json.loads(ln.replace("$DIR", json.dumps(str(self.wd))[1:-1]))
            for ln in fixture.read_text(encoding="utf-8").splitlines()
            if ln.strip()
        ]
        self.assertEqual(len(rows), 2)

        pre_code, pre_err, pre_req = self._send_raw(rows[0]["hook_name"], rows[0]["payload"])
        self.assertEqual(pre_code, 0, pre_err)
        self.assertIsNotNone(pre_req)
        assert pre_req is not None
        self.assertEqual(pre_req["event"]["moment"], "before_tool")
        self.assertEqual(pre_req["event"]["session"], "f3f80789-8514-41ab-ab27-4252c8536932")
        self.assertFalse(pre_req["foreground_hold"])
        pre_tool = pre_req["event"]["tool"]
        self.assertEqual(pre_tool["name"], "Bash")
        self.assertEqual(pre_tool["id"], "toolu_01WGCF5LFobficqC4VyuemV1")
        self.assertIsNone(pre_tool["writes"])
        self.assertIn("git commit -q --no-edit", pre_tool["command"])
        self.assertEqual((pre_tool["background"], pre_tool["ok"], pre_tool["task_id"]), (True, None, None))

        post_code, post_err, post_req = self._send_raw(rows[1]["hook_name"], rows[1]["payload"])
        self.assertEqual(post_code, 0, post_err)
        self.assertIsNotNone(post_req)
        assert post_req is not None
        self.assertEqual(post_req["event"]["moment"], "after_tool")
        post_tool = post_req["event"]["tool"]
        self.assertEqual(post_tool["id"], "toolu_01WGCF5LFobficqC4VyuemV1")
        self.assertEqual(post_tool["command"], pre_tool["command"])
        self.assertEqual((post_tool["background"], post_tool["ok"], post_tool["task_id"]), (True, None, "bvzdv0407"))

    def test_builtin_vs_mcp_error_outcomes_powershell_repl_and_path_fallbacks(self):
        # 1. Built-in string/object errors vs unknown/null responses vs MCP errors (never turn failure into ok=True)
        outcome_cases = [
            ("Edit", {"file_path": "src/a.rs"}, "Error: old_string not found", False, ["src/a.rs"]),
            ("Write", {"file_path": "src/a.rs", "content": "x"}, {"is_error": True}, False, ["src/a.rs"]),
            ("Read", {"file_path": "src/a.rs"}, "Error: ENOENT", False, []),
            ("Read", {"file_path": "src/a.rs"}, {"isError": True}, False, []),
            ("Edit", {"file_path": "src/a.rs"}, None, None, ["src/a.rs"]),
            ("Bash", {"command": "cargo test"}, None, None, None),
            ("Bash", {"command": "cargo test"}, {"stdout": "ok"}, None, None),
            ("Bash", {"command": "cargo test"}, {"is_error": True, "exit_code": 0}, False, None),
            ("PowerShell", {"command": "cargo test"}, {"stdout": "ok", "interrupted": False}, True, None),
            ("PowerShell", {"command": "cargo test"}, {}, None, None),
            ("PowerShell", {"command": "cargo test"}, {"interrupted": True}, False, None),
            ("mcp__fs__write", {"path": "a.rs"}, {"isError": True}, False, None),
            ("mcp__fs__write", {"path": "a.rs"}, {"ok": True}, True, None),
        ]
        for name, tool_input, resp, want_ok, want_writes in outcome_cases:
            payload = {"tool_name": name, "tool_input": tool_input}
            if resp is not None:
                payload["tool_response"] = resp
            t = self._expect_frame("PostToolUse", payload)["event"]["tool"]
            self.assertEqual((t["ok"], t["background"], t["writes"]), (want_ok, False, want_writes), f"{name}/{resp!r}: {t}")

        # 2. PowerShell & REPL PreToolUse acquire foreground_hold
        for name, tool_input, want_cmd in (
            ("PowerShell", {"command": "cargo test", "run_in_background": False}, "cargo test"),
            ("REPL", {"code": "1+1"}, None),
        ):
            req = self._expect_frame("PreToolUse", {"tool_name": name, "tool_use_id": f"tu-{name}", "tool_input": tool_input})
            self.assertTrue(req["foreground_hold"], name)
            self.assertEqual((req["event"]["tool"]["command"], req["event"]["tool"]["writes"]), (want_cmd, None))

        # 3. Path/look fallbacks (NotebookRead, NotebookEdit, Read notebook_path, Grep/Glob/LS, native PostToolUse Write)
        path_cases = [
            ("NotebookRead", {"notebook_path": "a.ipynb"}, {"cells": []}, [], ["a.ipynb"], [], []),
            ("NotebookEdit", {"notebook_path": "  ", "file_path": "fallback.ipynb"}, {"ok": True}, ["fallback.ipynb"], [], [], []),
            ("Read", {"notebook_path": "nb.ipynb"}, {"ok": True}, [], ["nb.ipynb"], [], []),
            ("Grep", {"path": "src", "pattern": "fn"}, {"matches": []}, [], ["src"], [], []),
            ("Glob", {"pattern": "*.rs"}, {"files": []}, [], [], [], []),
            ("LS", {"path": "docs"}, {"entries": []}, [], ["docs"], [], []),
            ("Write", {"file_path": "file.txt", "content": "hi"}, {"filePath": "file.txt", "type": "create"}, ["file.txt"], [], [], ["file.txt"]),
        ]
        for name, tool_input, resp, want_w, want_l, want_r, want_wfw in path_cases:
            t = self._expect_frame("PostToolUse", {
                "tool_name": name, "tool_use_id": "tu-path", "tool_input": tool_input, "tool_response": resp,
            })["event"]["tool"]
            self.assertEqual((t["id"], t["writes"], t["looks"], t["reads"], t["whole_file_writes"]), ("tu-path", want_w, want_l, want_r, want_wfw), f"{name}: {t}")

        # 4. PostToolUseFailure with omitted hook_event_name (CLI fallback) + subagent identity (claude_e2e parity)
        code, err, fail_req = self._send_raw("PostToolUseFailure", {
            "session_id": "sess-e2e", "cwd": str(self.wd), "agent_id": "child", "agent_type": "reviewer",
            "tool_name": "Bash", "tool_use_id": "toolu_e2e_2", "tool_input": {"command": "cargo test"},
            "error": "Exit code 101\ntest failed", "is_interrupt": False,
        })
        self.assertEqual(code, 0, err)
        assert fail_req is not None
        self.assertEqual(fail_req["event"]["moment"], "after_tool")
        self.assertEqual(fail_req["event"]["subagent"], {"id": "child", "kind": "reviewer", "parent": None, "parent_is_root": False})
        self.assertEqual((fail_req["event"]["tool"]["id"], fail_req["event"]["tool"]["ok"], fail_req["event"]["tool"]["background"]), ("toolu_e2e_2", False, False))

    def test_turn_end_legacy_unverified_errors_subagent_and_validation_parity(self):
        # 1. Legacy Stop omitting background_tasks or with null keeps background absent (Unverified, never False)
        for extra in ({}, {"background_tasks": None}):
            te = self._expect_frame("Stop", {"stop_hook_active": False, **extra})["event"]["turn_end"]
            self.assertEqual(te, {"outcome": "normal", "can_continue": True, "continued": False})

        # 2. Continued Stop with running background_tasks + session_crons (claude_events parity)
        te_bg = self._expect_frame("Stop", {
            "stop_hook_active": True,
            "background_tasks": [{"id": "task-001", "status": "running"}],
            "session_crons": [{"id": "cron-001"}],
        })["event"]["turn_end"]
        self.assertEqual(te_bg, {"outcome": "normal", "background": True, "can_continue": True, "continued": True})

        # 3. Stop failure markers vs empty/falsy error values
        for fail_extra in (
            {"error": "rate_limit_exceeded"},
            {"error": {"code": 500}},
            {"error": 500},
            {"stop_reason": " RATE_LIMIT "},
            {"stop_reason": "max-tokens"},
            {"is_error": False, "interrupted": True},
        ):
            te = self._expect_frame("Stop", {"background_tasks": [], **fail_extra})["event"]["turn_end"]
            self.assertEqual(te["outcome"], "failed", f"{fail_extra}: {te}")
        for ok_err in ("", "   ", False, None, {}, []):
            te = self._expect_frame("Stop", {"background_tasks": [], "error": ok_err})["event"]["turn_end"]
            self.assertEqual(te["outcome"], "normal", f"error={ok_err!r}: {te}")

        # 4. StopFailure with error cannot continue; SubagentStop omitted-bg and failed still end subagent
        sf = self._expect_frame("StopFailure", {"error": "rate_limit_exceeded"})
        self.assertEqual(sf["event"]["turn_end"], {"outcome": "failed", "can_continue": False, "continued": False})
        self.assertIs(sf["replies"]["continue"], False)

        sub_legacy = self._expect_frame("SubagentStop", {"agent_id": "sub-leg", "stop_hook_active": False})
        self.assertNotIn("background", sub_legacy["event"]["turn_end"])
        self.assertEqual(sub_legacy["event"]["subagent"]["moment"], "end")

        sub_fail = self._expect_frame("SubagentStop", {"agent_id": "sub-err", "error": "tool crashed", "background_tasks": []})
        self.assertEqual(sub_fail["event"]["turn_end"]["outcome"], "failed")
        self.assertEqual(sub_fail["event"]["subagent"]["moment"], "end")

        # 5. Blank session_id/cwd trimmed to None/process-cwd (host_rules parity)
        c_blank, e_blank, req_blank = self._send_raw("SessionStart", {
            "hook_event_name": "SessionStart", "session_id": "   ", "cwd": "\t \n",
        })
        self.assertEqual(c_blank, 0, e_blank)
        assert req_blank is not None
        self.assertIsNone(req_blank["event"]["session"])
        self.assertEqual(os.path.realpath(req_blank["event"]["cwd"]), os.path.realpath(self.wd))

        # 6. Validation errors matching built-in claude_events.rs (never launch base)
        bad_payloads = [
            ("PreToolUse", {"hook_event_name": "PreToolUse"}),
            ("PreToolUse", {"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": []}),
            ("PostToolUse", {"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": 123, "tool_input": {}}),
            ("SessionStart", {"hook_event_name": "SessionStart", "session_id": 123}),
            ("Stop", {"hook_event_name": "Stop", "stop_hook_active": "yes"}),
            ("Stop", {"hook_event_name": "Stop", "background_tasks": {}}),
            ("SubagentStop", {"hook_event_name": "SubagentStop", "agent_id": "   "}),
        ]
        for hook, payload in bad_payloads:
            code, _, frame = self._send_raw(hook, payload)
            self.assertNotEqual(code, 0, f"expected validation error for {hook}: {payload}")
            self.assertIsNone(frame, f"invalid {hook} must not launch base: {payload}")


if __name__ == "__main__":
    unittest.main()
