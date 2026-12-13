#!/usr/bin/env python3
"""Unit tests for on-demand Claude Code subagent lineage lookup (`lookups: ["lineage"]`).

Covers:
  - Declaration only on subagent hooks; main-session requests stay unchanged
  - Lazy on-demand reading (0 file reads when base does not ask; 0-proc PreToolUse short-circuit)
  - Positive lineage resolution (`parent_is_root`, `parent`, exact 64 KiB boundary, no raw metadata leak)
  - Negative cases returning `result: null` (missing/wrong session/unsafe id/symlink/>64 KiB/FIFO/dir/malformed/ambiguous)
  - Explicit rejection without ack on unknown/undeclared/duplicate/bad-version/malformed/timeout lookup frames
  - End-to-end duplex delivery with `ack: true` (write-before-ack and partial-write non-confirmation)
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from test_claude_host import ADAPTER, make_env, run_cmd, tree_snapshot, write_exec
from test_claude_wire_safety import PartialFailStream
from claude_host.json_wire import exchange_with_base

LINEAGE_MOCK = """#!/usr/bin/env python3
import json, os, sys, time

cfg = json.loads(open(os.environ["LIN_CFG"], encoding="utf-8").read())
log_path = os.environ["LIN_LOG"]
rec = {"argv": sys.argv[1:], "frames": [], "events": []}

def save():
    with open(log_path, "w", encoding="utf-8") as fh:
        fh.write(json.dumps(rec, ensure_ascii=False) + "\\n")

def send_raw(text):
    sys.stdout.buffer.write(text.encode("utf-8"))
    sys.stdout.buffer.flush()

def send_obj(obj):
    send_raw(json.dumps(obj, ensure_ascii=False) + "\\n")

line1 = sys.stdin.buffer.readline()
if not line1:
    save()
    sys.exit(1)
rec["frames"].append(json.loads(line1.decode("utf-8")))
rec["events"].append("got_req")
save()

for step in cfg.get("steps", []):
    kind = step["kind"]
    if kind == "send_raw":
        send_raw(step["raw"])
        rec["events"].append("sent_raw")
    elif kind == "send_obj":
        send_obj(step["obj"])
        rec["events"].append(step.get("tag", "sent_obj"))
    elif kind == "read_frame":
        ln = sys.stdin.buffer.readline()
        if not ln:
            rec["events"].append("eof")
            save()
            sys.exit(step.get("eof_exit", 1))
        rec["frames"].append(json.loads(ln.decode("utf-8")))
        rec["events"].append(step.get("tag", "got_frame"))
    elif kind == "sleep":
        time.sleep(step["secs"])
    save()

sys.exit(cfg.get("exit_code", 0))
"""


class ClaudeLineageTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-lineage-"))
        self.home = self.tmp / "home"
        self.wd = self.tmp / "wd"
        self.transcripts = self.tmp / "transcripts"
        self.home.mkdir()
        self.wd.mkdir()
        self.transcripts.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _mock_env(self, cfg: dict, timeout_env: str = "3.0") -> tuple[dict, Path]:
        mock_bin = self.tmp / "mock-lineage-agent"
        cfg_path = self.tmp / "lin-cfg.json"
        log_path = self.tmp / "lin-log.json"
        if log_path.exists():
            log_path.unlink()
        write_exec(mock_bin, LINEAGE_MOCK)
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "LIN_CFG": str(cfg_path),
            "LIN_LOG": str(log_path),
            "AIGIT_CLAUDE_HOST_TIMEOUT": timeout_env,
        })
        return env, log_path

    def _read_log(self, log_path: Path) -> dict:
        self.assertTrue(log_path.exists(), "mock base was never invoked")
        return json.loads(log_path.read_text(encoding="utf-8").strip())

    def _meta_file(self, session: str, agent_id: str) -> Path:
        sub_dir = self.transcripts / session / "subagents"
        sub_dir.mkdir(parents=True, exist_ok=True)
        return sub_dir / f"agent-{agent_id}.meta.json"

    def _transcript_path(self, session: str) -> str:
        return str(self.transcripts / f"{session}.jsonl")

    def _sub_payload(self, hook: str = "PostToolUse", session: str | None = "sess-1", agent_id: str = "sub-1", **extra) -> dict:
        payload: dict = {"hook_event_name": hook, "cwd": str(self.wd), "agent_id": agent_id, "agent_type": "worker"}
        if session is not None:
            payload["session_id"] = session
            payload["transcript_path"] = self._transcript_path(session)
        if hook in ("PreToolUse", "PostToolUse", "PostToolUseFailure"):
            payload.setdefault("tool_name", "Edit")
            payload.setdefault("tool_input", {"file_path": "src/a.rs"})
            if hook == "PostToolUse":
                payload.setdefault("tool_response", {"ok": True})
        payload.update(extra)
        return payload

    def _ask_lineage_cfg(self, reply: dict | None = None, ack: bool = False) -> dict:
        steps = [
            {"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}, "tag": "asked"},
            {"kind": "read_frame", "tag": "got_lookup"},
            {"kind": "send_obj", "obj": {"version": 1, "ok": True, "reply": reply or {"kind": "nothing"}, "ack": ack}, "tag": "sent_reply"},
        ]
        if ack:
            steps.extend([
                {"kind": "read_frame", "tag": "got_ack"},
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "confirmed": True}, "tag": "sent_confirm"},
            ])
        return {"steps": steps}

    def test_declaration_scope_and_main_session_unchanged(self):
        reply_only = {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "reply": {"kind": "nothing"}, "ack": False}}]}
        main_cases = [
            ("SessionStart", {"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd)}),
            ("SessionEnd", {"hook_event_name": "SessionEnd", "session_id": "s1", "cwd": str(self.wd)}),
            ("UserPromptSubmit", {"hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": str(self.wd)}),
            ("PreToolUse", {"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_input": {"command": "echo hi"}}),
            ("PostToolUse", {"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Edit", "tool_input": {"file_path": "a.rs"}, "tool_response": {}}),
            ("PostToolUseFailure", {"hook_event_name": "PostToolUseFailure", "session_id": "s1", "cwd": str(self.wd), "tool_name": "Bash", "tool_input": {"command": "false"}}),
            ("Stop", {"hook_event_name": "Stop", "session_id": "s1", "cwd": str(self.wd)}),
            ("StopFailure", {"hook_event_name": "StopFailure", "session_id": "s1", "cwd": str(self.wd)}),
        ]
        for hook, payload in main_cases:
            env, log_path = self._mock_env(reply_only)
            r = run_cmd([str(ADAPTER), "hook", hook], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"{hook}: {r.stderr}")
            req = self._read_log(log_path)["frames"][0]
            self.assertNotIn("lookups", req, f"main-session {hook} must omit lookups")

        sub_cases = [
            ("PreToolUse", self._sub_payload("PreToolUse", tool_name="Bash", tool_input={"command": "echo hi"})),
            ("PostToolUse", self._sub_payload("PostToolUse")),
            ("PostToolUseFailure", self._sub_payload("PostToolUseFailure", tool_name="Bash", tool_input={"command": "false"})),
            ("SubagentStop", self._sub_payload("SubagentStop")),
        ]
        for hook, payload in sub_cases:
            env, log_path = self._mock_env(reply_only)
            r = run_cmd([str(ADAPTER), "hook", hook], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"sub {hook}: {r.stderr}")
            rec = self._read_log(log_path)
            self.assertEqual(len(rec["frames"]), 1)
            self.assertEqual(rec["frames"][0].get("lookups"), ["lineage"], f"sub {hook} must declare lineage")
            self.assertIsNone(rec["frames"][0]["event"]["raw"])

        # Ordinary PreToolUse still short-circuits with 0 processes even when agent_id is present.
        env, log_path = self._mock_env(reply_only)
        r_sc = run_cmd([str(ADAPTER), "hook", "PreToolUse"], self.wd, env, json.dumps(
            self._sub_payload("PreToolUse", tool_name="Read", tool_input={"file_path": "a.rs"}),
        ))
        self.assertEqual(r_sc.returncode, 0, r_sc.stderr)
        self.assertEqual(r_sc.stdout, "")
        self.assertFalse(log_path.exists(), "ordinary subagent PreToolUse must still short-circuit")

    def test_lazy_read_skips_disk_when_base_does_not_ask(self):
        self._meta_file("sess-1", "sub-1").write_text('{"parentAgentId":"p1","spawnDepth":2}', encoding="utf-8")
        from claude_host import hooks as hooks_mod

        payload = self._sub_payload("PostToolUse")
        req, workdir, short_circuit, err = hooks_mod.build_hook_request("PostToolUse", payload)
        self.assertIsNone(err)
        self.assertFalse(short_circuit)
        assert req is not None and workdir is not None

        env_no_ask, log_no_ask = self._mock_env({
            "steps": [
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "reply": {"kind": "context", "text": "ok"}, "ack": True}},
                {"kind": "read_frame", "tag": "got_ack"},
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "confirmed": True}},
            ],
        })
        out_chunks: list[bytes] = []

        class CaptureStream:
            def write(self, data):
                raw = bytes(data)
                out_chunks.append(raw)
                return len(raw)

            def flush(self):
                pass

        with mock.patch.dict(os.environ, env_no_ask, clear=True):
            spy = mock.Mock(side_effect=AssertionError("must not read lineage unless base asks"))
            code = exchange_with_base(
                env_no_ask["AIGIT_AGENT_BIN"], str(ADAPTER), workdir, "PostToolUse", req, hooks_mod.render_claude_reply,
                out_stream=CaptureStream(), lookup_handlers={"lineage": spy},
            )
        self.assertEqual(code, 0)
        self.assertEqual(spy.call_count, 0)
        self.assertEqual(json.loads(b"".join(out_chunks).decode("utf-8"))["hookSpecificOutput"]["additionalContext"], "ok")
        rec = self._read_log(log_no_ask)
        self.assertEqual(rec["frames"][1], {"version": 1, "written": True})

    def test_positive_lineage_parent_root_boundary_and_no_raw_leak(self):
        before = tree_snapshot(self.wd)
        cases = [
            ("root-empty-parent", "sub-r1", {"parentAgentId": "", "spawnDepth": 1, "description": "SECRET_PROMPT", "agentType": "Explore"}, {"parent_is_root": True}),
            ("root-omitted-parent", "sub-r2", {"spawnDepth": 1, "rawNotes": "PRIVATE"}, {"parent_is_root": True}),
            ("root-null-parent", "sub-r3", {"parentAgentId": None, "spawnDepth": 1}, {"parent_is_root": True}),
            ("nested-depth2", "sub-c1", {"parentAgentId": "parent-1", "spawnDepth": 2, "prompt": "SECRET"}, {"parent": "parent-1"}),
            ("nested-no-depth", "sub-c2", {"parentAgentId": "parent_2"}, {"parent": "parent_2"}),
        ]
        for label, agent_id, meta, want in cases:
            self._meta_file("sess-1", agent_id).write_text(json.dumps(meta), encoding="utf-8")
            env, log_path = self._mock_env(self._ask_lineage_cfg())
            r = run_cmd([str(ADAPTER), "hook", "PostToolUse"], self.wd, env, json.dumps(self._sub_payload("PostToolUse", agent_id=agent_id)))
            self.assertEqual(r.returncode, 0, f"{label}: {r.stderr}")
            rec = self._read_log(log_path)
            self.assertEqual(rec["frames"][1], {"version": 1, "lookup": "lineage", "result": want}, label)
            serialized = json.dumps(rec["frames"])
            self.assertNotIn("SECRET", serialized)
            self.assertNotIn("PRIVATE", serialized)

        # Exact 64 KiB (65536 bytes) meta file is accepted.
        prefix = '{"parentAgentId":"parent-64k","spawnDepth":2,"pad":"'
        suffix = '"}'
        exact_64k = prefix + ("x" * (65536 - len(prefix) - len(suffix))) + suffix
        self.assertEqual(len(exact_64k.encode("utf-8")), 65536)
        self._meta_file("sess-1", "sub-64k").write_bytes(exact_64k.encode("utf-8"))
        env, log_path = self._mock_env(self._ask_lineage_cfg())
        r = run_cmd([str(ADAPTER), "hook", "SubagentStop"], self.wd, env, json.dumps(self._sub_payload("SubagentStop", agent_id="sub-64k")))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self._read_log(log_path)["frames"][1], {"version": 1, "lookup": "lineage", "result": {"parent": "parent-64k"}})
        self.assertEqual(tree_snapshot(self.wd), before, "lineage lookup must not modify user workdir")

    def test_negative_metadata_and_path_cases_return_null(self):
        # Write a real valid file so wrong-session / bad-id / symlink traps prove they never return it.
        valid_meta = self._meta_file("sess-1", "sub-good")
        valid_meta.write_text('{"parentAgentId":"parent-real","spawnDepth":2}', encoding="utf-8")

        def run_case(label: str, payload: dict) -> None:
            env, log_path = self._mock_env(self._ask_lineage_cfg())
            r = run_cmd([str(ADAPTER), "hook", payload["hook_event_name"]], self.wd, env, json.dumps(payload))
            self.assertEqual(r.returncode, 0, f"{label}: {r.stderr}")
            rec = self._read_log(log_path)
            self.assertEqual(rec["frames"][1], {"version": 1, "lookup": "lineage", "result": None}, label)

        # Path / session / agent_id validation negatives
        p_no_tp = self._sub_payload("PostToolUse", agent_id="sub-good")
        p_no_tp.pop("transcript_path")
        run_case("missing-transcript-path", p_no_tp)
        run_case("missing-session-id", self._sub_payload("PostToolUse", session=None, agent_id="sub-good"))
        run_case("wrong-session-transcript", self._sub_payload("PostToolUse", session="sess-other", agent_id="sub-good", transcript_path=self._transcript_path("sess-1")))
        run_case("non-jsonl-ext", self._sub_payload("PostToolUse", agent_id="sub-good", transcript_path=str(self.transcripts / "sess-1.json")))
        run_case("uppercase-ext", self._sub_payload("PostToolUse", agent_id="sub-good", transcript_path=str(self.transcripts / "sess-1.JSONL")))
        run_case("dev-null-transcript", self._sub_payload("PostToolUse", agent_id="sub-good", transcript_path="/dev/null"))
        run_case("relative-transcript", self._sub_payload("PostToolUse", agent_id="sub-good", transcript_path="sess-1.jsonl"))
        run_case("traversal-agent-id", self._sub_payload("PostToolUse", agent_id="../sub-good"))
        run_case("dot-agent-id", self._sub_payload("PostToolUse", agent_id="sub.good"))
        run_case("missing-meta-file", self._sub_payload("PostToolUse", agent_id="sub-absent"))

        # Malformed / ambiguous / contradictory JSON content negatives
        bad_contents = [
            ("empty-file", b""),
            ("invalid-utf8", b"\xff\xfe"),
            ("bad-json", b"{not-json"),
            ("dup-key", b'{"parentAgentId":"p1","parentAgentId":"p2","spawnDepth":2}'),
            ("nan-json", b'{"parentAgentId":"","spawnDepth":1,"x":NaN}'),
            ("array-json", b'["parent-1"]'),
            ("empty-obj", b"{}"),
            ("depth2-no-parent", b'{"parentAgentId":"","spawnDepth":2}'),
            ("depth0", b'{"parentAgentId":"","spawnDepth":0}'),
            ("depth-bool-true", b'{"parentAgentId":"","spawnDepth":true}'),
            ("depth-str-1", b'{"parentAgentId":"","spawnDepth":"1"}'),
            ("depth-float-1", b'{"parentAgentId":"","spawnDepth":1.0}'),
            ("whitespace-parent", b'{"parentAgentId":"   ","spawnDepth":1}'),
            ("int-parent", b'{"parentAgentId":123,"spawnDepth":1}'),
            ("contradictory-parent-and-depth1", b'{"parentAgentId":"p1","spawnDepth":1}'),
            ("self-parent", b'{"parentAgentId":"sub-bad-self-parent","spawnDepth":2}'),
            ("newline-parent", b'{"parentAgentId":"p1\\n","spawnDepth":2}'),
            ("oversized-64k-plus-1", ('{"parentAgentId":"p1","spawnDepth":2,"pad":"' + ("a" * (65537 - len('{"parentAgentId":"p1","spawnDepth":2,"pad":""}'))) + '"}').encode("utf-8")),
        ]
        self.assertEqual(len(bad_contents[-1][1]), 65537)
        for label, raw in bad_contents:
            aid = f"sub-bad-{label}"
            self._meta_file("sess-1", aid).write_bytes(raw)
            run_case(label, self._sub_payload("PostToolUse", agent_id=aid))

    def test_symlinks_and_special_files_return_null_without_blocking(self):
        real_meta = self.tmp / "real.meta.json"
        real_meta.write_text('{"parentAgentId":"p-real","spawnDepth":2}', encoding="utf-8")

        def run_null(label: str, session: str, agent_id: str) -> None:
            env, log_path = self._mock_env(self._ask_lineage_cfg(), timeout_env="2.0")
            r = run_cmd([str(ADAPTER), "hook", "PostToolUse"], self.wd, env, json.dumps(self._sub_payload("PostToolUse", session=session, agent_id=agent_id)), timeout=5)
            self.assertEqual(r.returncode, 0, f"{label}: {r.stderr}")
            self.assertEqual(self._read_log(log_path)["frames"][1], {"version": 1, "lookup": "lineage", "result": None}, label)

        # Directory at meta path
        dir_meta = self._meta_file("sess-dir", "sub-1")
        dir_meta.mkdir()
        run_null("meta-is-dir", "sess-dir", "sub-1")

        if os.name == "posix":
            # 1. Symlink at meta file
            sym_meta = self._meta_file("sess-symfile", "sub-1")
            os.symlink(str(real_meta), str(sym_meta))
            run_null("meta-symlink", "sess-symfile", "sub-1")

            # 2. Symlink at subagents/ dir
            real_sub_dir = self.tmp / "real-subagents"
            real_sub_dir.mkdir()
            shutil.copy2(real_meta, real_sub_dir / "agent-sub-1.meta.json")
            sess_sym_sub = self.transcripts / "sess-symsub"
            sess_sym_sub.mkdir()
            os.symlink(str(real_sub_dir), str(sess_sym_sub / "subagents"))
            run_null("subagents-dir-symlink", "sess-symsub", "sub-1")

            # 3. Symlink at <session_id>/ dir
            real_sess_dir = self.tmp / "real-sess"
            (real_sess_dir / "subagents").mkdir(parents=True)
            shutil.copy2(real_meta, real_sess_dir / "subagents" / "agent-sub-1.meta.json")
            os.symlink(str(real_sess_dir), str(self.transcripts / "sess-symsess"))
            run_null("session-dir-symlink", "sess-symsess", "sub-1")

            # 4. FIFO (special file) must be rejected immediately without hanging
            fifo_meta = self._meta_file("sess-fifo", "sub-1")
            os.mkfifo(str(fifo_meta))
            t0 = time.monotonic()
            run_null("meta-fifo", "sess-fifo", "sub-1")
            self.assertLess(time.monotonic() - t0, 2.5)

    def test_protocol_errors_unknown_undeclared_duplicate_and_bad_version_reject_without_ack(self):
        self._meta_file("sess-1", "sub-1").write_text('{"parentAgentId":"p1","spawnDepth":2}', encoding="utf-8")

        error_cases = [
            ("unknown-wake-address", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "wake_address", "previous": None}}]}),
            ("unknown-custom", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "future_query"}}]}),
            ("undeclared-on-main-stop", {"hook_event_name": "Stop", "session_id": "sess-1", "cwd": str(self.wd)}, {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}}]}),
            ("duplicate-lineage", self._sub_payload("SubagentStop"), {"steps": [
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}},
                {"kind": "read_frame", "tag": "ans1"},
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}},
                {"kind": "read_frame", "tag": "must_not_send_ans2", "eof_exit": 1},
            ]}),
            ("version-2-lookup", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": 2, "ok": True, "lookup": "lineage"}}]}),
            ("version-bool-lookup", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": True, "ok": True, "lookup": "lineage"}}]}),
            ("non-str-lookup", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": 123}}]}),
            ("hybrid-lookup-and-reply", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage", "reply": {"kind": "continue", "reason": "x"}, "ack": True}}]}),
            ("dup-key-in-lookup", self._sub_payload("SubagentStop"), {"steps": [{"kind": "send_raw", "raw": '{"version":1,"ok":true,"lookup":"lineage","lookup":"lineage"}\n'}]}),
            ("base-error-after-lookup", self._sub_payload("SubagentStop"), {"steps": [
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}},
                {"kind": "read_frame", "tag": "ans1"},
                {"kind": "send_obj", "obj": {"version": 1, "ok": False, "message": "会话已切换"}},
            ], "exit_code": 1}),
            ("hang-after-lookup", self._sub_payload("SubagentStop"), {"steps": [
                {"kind": "send_obj", "obj": {"version": 1, "ok": True, "lookup": "lineage"}},
                {"kind": "read_frame", "tag": "ans1"},
                {"kind": "sleep", "secs": 5.0},
            ]}),
        ]
        for label, payload, cfg in error_cases:
            env, log_path = self._mock_env(cfg, timeout_env="0.35")
            t0 = time.monotonic()
            r = run_cmd([str(ADAPTER), "hook", payload["hook_event_name"]], self.wd, env, json.dumps(payload), timeout=5)
            self.assertNotEqual(r.returncode, 0, f"{label} must fail")
            self.assertEqual(r.stdout, "", f"{label} must not emit stdout")
            self.assertTrue(r.stderr.strip(), f"{label} must report error on stderr")
            self.assertLess(time.monotonic() - t0, 3.0, f"{label} timed out")
            rec = self._read_log(log_path)
            for frame in rec["frames"][1:]:
                self.assertNotIn("written", frame, f"{label} must never send ack: {rec}")
            if label == "duplicate-lineage":
                self.assertEqual(len(rec["frames"]), 2, f"duplicate lookup must not receive a 2nd answer: {rec}")

    def test_lookup_followed_by_ack_delivery_and_partial_write_protection(self):
        self._meta_file("sess-1", "sub-ack").write_text('{"parentAgentId":"parent-ack","spawnDepth":2}', encoding="utf-8")

        # 1. SubagentStop: lookup -> continue with ack:true -> native block stdout -> written:true -> confirmed
        env, log_path = self._mock_env(self._ask_lineage_cfg(reply={"kind": "continue", "reason": "请处理冲突"}, ack=True))
        r = run_cmd([str(ADAPTER), "hook", "SubagentStop"], self.wd, env, json.dumps(self._sub_payload("SubagentStop", agent_id="sub-ack")))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), {"decision": "block", "reason": "请处理冲突"})
        rec = self._read_log(log_path)
        self.assertEqual(len(rec["frames"]), 3)
        self.assertEqual(rec["frames"][1], {"version": 1, "lookup": "lineage", "result": {"parent": "parent-ack"}})
        self.assertEqual(rec["frames"][2], {"version": 1, "written": True})

        # 2. PreToolUse Write: lookup (root) -> deny with ack:true -> native deny stdout -> written:true
        self._meta_file("sess-1", "sub-root").write_text('{"parentAgentId":"","spawnDepth":1}', encoding="utf-8")
        env2, log_path2 = self._mock_env(self._ask_lineage_cfg(reply={"kind": "deny", "reason": "先重读文件"}, ack=True))
        r2 = run_cmd([str(ADAPTER), "hook", "PreToolUse"], self.wd, env2, json.dumps(
            self._sub_payload("PreToolUse", agent_id="sub-root", tool_name="Write", tool_input={"file_path": "a.rs"}),
        ))
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertEqual(json.loads(r2.stdout), {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "先重读文件"}})
        rec2 = self._read_log(log_path2)
        self.assertEqual(rec2["frames"][1], {"version": 1, "lookup": "lineage", "result": {"parent_is_root": True}})
        self.assertEqual(rec2["frames"][2], {"version": 1, "written": True})

        # 2b. PostToolUse: lookup returns null (missing meta) -> context with ack:true still delivers & confirms
        env2b, log_path2b = self._mock_env(self._ask_lineage_cfg(reply={"kind": "context", "text": "同伴已更新"}, ack=True))
        r2b = run_cmd([str(ADAPTER), "hook", "PostToolUse"], self.wd, env2b, json.dumps(self._sub_payload("PostToolUse", agent_id="sub-missing-ack")))
        self.assertEqual(r2b.returncode, 0, r2b.stderr)
        self.assertEqual(json.loads(r2b.stdout), {"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": "同伴已更新"}})
        rec2b = self._read_log(log_path2b)
        self.assertEqual(rec2b["frames"][1], {"version": 1, "lookup": "lineage", "result": None})
        self.assertEqual(rec2b["frames"][2], {"version": 1, "written": True})

        # 3. Partial stdout failure after successful lookup MUST send written:false (never written:true)
        from claude_host import hooks as hooks_mod
        from claude_host.lineage import resolve_claude_lineage

        payload = self._sub_payload("SubagentStop", agent_id="sub-ack")
        req, workdir, _, err = hooks_mod.build_hook_request("SubagentStop", payload)
        self.assertIsNone(err)
        assert req is not None and workdir is not None
        env3, log_path3 = self._mock_env(self._ask_lineage_cfg(reply={"kind": "continue", "reason": "必须写全再确认"}, ack=True))
        with mock.patch.dict(os.environ, env3, clear=True):
            code = exchange_with_base(
                env3["AIGIT_AGENT_BIN"], str(ADAPTER), workdir, "SubagentStop", req, hooks_mod.render_claude_reply,
                out_stream=PartialFailStream(),
                lookup_handlers={"lineage": lambda _q: resolve_claude_lineage(payload)},
            )
        self.assertNotEqual(code, 0)
        rec3 = self._read_log(log_path3)
        self.assertEqual(rec3["frames"][1], {"version": 1, "lookup": "lineage", "result": {"parent": "parent-ack"}})
        self.assertEqual(rec3["frames"][2], {"version": 1, "written": False})


if __name__ == "__main__":
    unittest.main()
