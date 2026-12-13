#!/usr/bin/env python3
"""Wire safety tests for `aigit-agent-claude-code`.

Covers:
  - Write-complete-and-flush BEFORE sending `written: true` (proven via blocking OS pipe)
  - Partial / failed stdout write returns non-zero and NEVER confirms `written: true`
  - Protocol version mismatches (reply 1, reply 2, setup, wake)
  - Bounded timeouts (hang on reply 1, hang on partial line, hang on reply 2)
  - Incomplete / truncated frames (EOF, missing trailing newline, invalid JSON, oversized)

All tests use isolated temp directories and mock base processes (no real host).
"""

import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

from test_claude_host import ADAPTER, make_env, run_cmd, write_exec

WIRE_MOCK = """#!/usr/bin/env python3
import json, os, subprocess, sys, time

cfg = json.loads(open(os.environ["WIRE_CFG"], encoding="utf-8").read())
ev_log = os.environ["WIRE_EVENTS"]

def record(kind, extra=None):
    row = {"event": kind, "t": time.monotonic()}
    if extra:
        row.update(extra)
    with open(ev_log, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(row, ensure_ascii=False) + "\\n")
        fh.flush()

line1 = b""
mode = cfg["mode"]
if mode == "unread_stdin_hang":
    if cfg.get("spawn_grandchild"):
        gc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        open(cfg["gc_pid_file"], "w", encoding="utf-8").write(str(gc.pid))
    time.sleep(cfg.get("sleep", 10.0))
    sys.exit(0)

line1 = sys.stdin.buffer.readline()
record("got_req", {"bytes": len(line1)})

if mode == "descendant_holds_pipes_timeout":
    gc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    open(cfg["gc_pid_file"], "w", encoding="utf-8").write(str(gc.pid))
    if cfg.get("partial"):
        sys.stdout.buffer.write(b'{"version":1,"ok":true,"reply":')
        sys.stdout.buffer.flush()
    if cfg.get("parent_exits_early"):
        sys.exit(0)
    time.sleep(cfg.get("sleep", 10.0))
    sys.exit(0)
if mode == "hang_resp1":
    time.sleep(cfg.get("sleep", 5.0))
    sys.exit(0)
if mode == "partial_hang_resp1":
    sys.stdout.buffer.write(b'{"version":1,"ok":true,"reply":')
    sys.stdout.buffer.flush()
    time.sleep(cfg.get("sleep", 5.0))
    sys.exit(0)
if mode == "raw_eof_resp1":
    sys.stdout.buffer.write(cfg["raw"].encode("utf-8"))
    sys.stdout.buffer.flush()
    sys.exit(cfg.get("exit_code", 0))
if mode == "oversized_resp1":
    pad = "x" * (4 * 1024 * 1024 + 256)
    resp = {"version": 1, "ok": True, "ack": False, "reply": {"kind": "context", "text": pad}}
    try:
        sys.stdout.buffer.write((json.dumps(resp) + "\\n").encode("utf-8"))
        sys.stdout.buffer.flush()
    except BrokenPipeError:
        pass
    sys.exit(0)

resp1 = cfg["resp1"]
sys.stdout.buffer.write((json.dumps(resp1, ensure_ascii=False) + "\\n").encode("utf-8"))
sys.stdout.buffer.flush()
record("sent_resp1")

if cfg.get("read_ack"):
    line2 = sys.stdin.buffer.readline()
    if not line2:
        record("eof_before_ack")
        sys.exit(1)
    msg2 = json.loads(line2.decode("utf-8"))
    record("got_ack", {"msg": msg2})
    if mode == "hang_resp2":
        time.sleep(cfg.get("sleep", 5.0))
        sys.exit(0)
    if mode == "oversized_resp2":
        pad = "y" * (4 * 1024 * 1024 + 256)
        r2 = {"version": 1, "ok": True, "confirmed": True, "pad": pad}
        try:
            sys.stdout.buffer.write((json.dumps(r2) + "\\n").encode("utf-8"))
            sys.stdout.buffer.flush()
        except BrokenPipeError:
            pass
        sys.exit(0)
    if mode == "raw_eof_resp2":
        sys.stdout.buffer.write(cfg["raw2"].encode("utf-8"))
        sys.stdout.buffer.flush()
        sys.exit(cfg.get("exit_code", 0))
    resp2 = cfg.get("resp2", {"version": 1, "ok": True, "confirmed": msg2.get("written") is True})
    sys.stdout.buffer.write((json.dumps(resp2, ensure_ascii=False) + "\\n").encode("utf-8"))
    sys.stdout.buffer.flush()
    record("sent_resp2")
sys.exit(cfg.get("exit_code", 0))
"""


def load_adapter_module():
    loader = importlib.machinery.SourceFileLoader("aigit_agent_claude_code_mod", str(ADAPTER))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class PartialFailStream:
    """In-process stdout buffer that writes only the first half then stalls (returns 0)."""

    def __init__(self):
        self.chunks: list[bytes] = []
        self.calls = 0

    def write(self, data):
        self.calls += 1
        raw = bytes(data)
        if self.calls == 1:
            half = max(1, len(raw) // 2)
            self.chunks.append(raw[:half])
            return half
        return 0

    def flush(self):
        pass


class ClaudeHostWireSafetyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-wire-"))
        self.home = self.tmp / "home"
        self.wd = self.tmp / "wd"
        self.home.mkdir()
        self.wd.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _wire_env(self, cfg: dict, timeout_env: str = "0.5") -> tuple[dict, Path]:
        mock_bin = self.tmp / "wire-mock-agent"
        cfg_path = self.tmp / "wire-cfg.json"
        ev_log = self.tmp / "wire-events.jsonl"
        if ev_log.exists():
            ev_log.unlink()
        write_exec(mock_bin, WIRE_MOCK)
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        env = make_env(self.home, {
            "AIGIT_AGENT_BIN": str(mock_bin),
            "WIRE_CFG": str(cfg_path),
            "WIRE_EVENTS": str(ev_log),
            "AIGIT_CLAUDE_HOST_TIMEOUT": timeout_env,
        })
        return env, ev_log

    def _events(self, ev_log: Path) -> list[dict]:
        if not ev_log.exists():
            return []
        return [json.loads(ln) for ln in ev_log.read_text(encoding="utf-8").splitlines() if ln.strip()]

    def _stop_payload(self) -> str:
        return json.dumps({
            "hook_event_name": "Stop", "session_id": "s1",
            "cwd": str(self.wd), "background_tasks": [],
        })

    def test_write_before_ack_proven_with_blocking_stdout_pipe(self):
        # Large reply (> OS pipe buffer ~64 KiB on Linux) blocks stdout write until parent drains.
        big_reason = "请处理待办-" + ("A" * 200_000)
        env, ev_log = self._wire_env({
            "mode": "normal",
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": big_reason}},
            "read_ack": True,
        }, timeout_env="5.0")

        proc = subprocess.Popen(
            [str(ADAPTER), "hook", "Stop"], cwd=str(self.wd), env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        assert proc.stdin and proc.stdout and proc.stderr
        proc.stdin.write(self._stop_payload().encode("utf-8"))
        proc.stdin.close()

        # Wait until mock base sent resp1.
        deadline = time.monotonic() + 3.0
        while not any(e["event"] == "sent_resp1" for e in self._events(ev_log)):
            self.assertLess(time.monotonic(), deadline, "mock base did not send resp1 in time")
            time.sleep(0.02)

        # While stdout pipe is unread and full, adapter MUST NOT have sent `written: true` yet!
        time.sleep(0.25)
        mid_events = self._events(ev_log)
        self.assertFalse(
            any(e["event"] == "got_ack" for e in mid_events),
            f"adapter sent ack BEFORE completing stdout write: {mid_events}",
        )

        # Now drain stdout completely; only after that may `written: true` arrive.
        out_bytes = proc.stdout.read()
        err_bytes = proc.stderr.read()
        proc.stdout.close()
        proc.stderr.close()
        rc = proc.wait(timeout=5)
        self.assertEqual(rc, 0, err_bytes.decode("utf-8", errors="replace"))
        self.assertTrue(out_bytes.endswith(b"\n"))
        parsed = json.loads(out_bytes.decode("utf-8"))
        self.assertEqual(parsed, {"decision": "block", "reason": big_reason})

        final_events = self._events(ev_log)
        ack_ev = [e for e in final_events if e["event"] == "got_ack"]
        self.assertEqual(len(ack_ev), 1, final_events)
        self.assertEqual(ack_ev[0]["msg"], {"version": 1, "written": True})

    def test_broken_stdout_pipe_fails_and_never_confirms_written_true(self):
        big_reason = "断管保护-" + ("B" * 200_000)
        env, ev_log = self._wire_env({
            "mode": "normal",
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": big_reason}},
            "read_ack": True,
        }, timeout_env="5.0")

        proc = subprocess.Popen(
            [str(ADAPTER), "hook", "Stop"], cwd=str(self.wd), env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        assert proc.stdin and proc.stdout and proc.stderr
        proc.stdin.write(self._stop_payload().encode("utf-8"))
        proc.stdin.close()

        deadline = time.monotonic() + 3.0
        while not any(e["event"] == "sent_resp1" for e in self._events(ev_log)):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)

        # Read only 16 bytes (partial frame) then close stdout to trigger broken pipe!
        _ = proc.stdout.read(16)
        proc.stdout.close()
        err_bytes = proc.stderr.read()
        proc.stderr.close()
        rc = proc.wait(timeout=5)
        self.assertNotEqual(rc, 0, f"broken stdout write must exit non-zero (stderr={err_bytes!r})")

        final_events = self._events(ev_log)
        for ev in final_events:
            if ev["event"] == "got_ack":
                self.assertIs(ev["msg"]["written"], False, f"must never confirm written:true on broken pipe: {ev}")

    def test_partial_short_write_never_confirms_in_process(self):
        mod = load_adapter_module()
        env, ev_log = self._wire_env({
            "mode": "normal",
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "短写测试"}},
            "read_ack": True,
        }, timeout_env="3.0")

        old_env = dict(os.environ)
        try:
            os.environ.update(env)
            hook_input = {
                "version": 1,
                "event": {"host": "claude-code", "moment": "turn_end", "hook_name": "Stop", "session": "s1", "cwd": str(self.wd), "turn_end": {"outcome": "normal", "background": False, "can_continue": True, "continued": False}, "raw": None},
                "replies": {"context": False, "deny": False, "continue": True},
                "before_model": False, "foreground_hold": False,
                "wake": {"can_wake": False, "checks_idle": False},
                "wake_witness": {"kind": "keep"},
            }
            partial = PartialFailStream()
            code = mod.exchange_with_base(
                env["AIGIT_AGENT_BIN"], str(ADAPTER), str(self.wd), "Stop", hook_input, out_stream=partial,
            )
            self.assertNotEqual(code, 0)
            self.assertGreaterEqual(partial.calls, 2)
        finally:
            os.environ.clear()
            os.environ.update(old_env)

        events = self._events(ev_log)
        for ev in events:
            if ev["event"] == "got_ack":
                self.assertIs(ev["msg"]["written"], False, f"partial write must send written:false, got {ev}")

    def test_version_mismatches_rejected(self):
        # 1. Reply 1 wrong version (2 and boolean True)
        for bad_ver in (2, 0, True, "1"):
            env, ev_log = self._wire_env({
                "mode": "normal",
                "resp1": {"version": bad_ver, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "x"}},
                "read_ack": True,
            }, timeout_env="2.0")
            r = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env, self._stop_payload())
            self.assertNotEqual(r.returncode, 0, f"resp1 version={bad_ver!r} must fail")
            self.assertEqual(r.stdout, "")
            self.assertFalse(any(e["event"] == "got_ack" for e in self._events(ev_log)))

        # 2. Reply 2 (confirm frame) wrong version
        for bad_ver in (2, True):
            env, _ = self._wire_env({
                "mode": "normal",
                "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "ok"}},
                "read_ack": True,
                "resp2": {"version": bad_ver, "ok": True, "confirmed": True},
            }, timeout_env="2.0")
            r = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env, self._stop_payload())
            self.assertNotEqual(r.returncode, 0, f"resp2 version={bad_ver!r} must fail")

    def test_timeouts_and_incomplete_frames_rejected_bounded(self):
        # 1. Hang before reply 1 -> bounded timeout, empty stdout, non-zero
        env1, _ = self._wire_env({"mode": "hang_resp1", "sleep": 8.0}, timeout_env="0.35")
        t0 = time.monotonic()
        r1 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env1, self._stop_payload(), timeout=5)
        self.assertNotEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout, "")
        self.assertLess(time.monotonic() - t0, 3.0)

        # 2. Partial line without newline + hang -> bounded timeout, empty stdout, non-zero
        env2, _ = self._wire_env({"mode": "partial_hang_resp1", "sleep": 8.0}, timeout_env="0.35")
        t0 = time.monotonic()
        r2 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env2, self._stop_payload(), timeout=5)
        self.assertNotEqual(r2.returncode, 0)
        self.assertEqual(r2.stdout, "")
        self.assertLess(time.monotonic() - t0, 3.0)

        # 3. Incomplete/truncated frames on EOF (including valid JSON missing trailing '\n')
        for label, raw in (
            ("empty-eof", ""),
            ("half-json", '{"version":1,"ok":true,"reply":'),
            ("valid-json-no-newline", '{"version":1,"ok":true,"ack":false,"reply":{"kind":"nothing"}}'),
            ("non-object-json", '[1,true]\n'),
        ):
            env3, _ = self._wire_env({"mode": "raw_eof_resp1", "raw": raw}, timeout_env="2.0")
            r3 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env3, self._stop_payload())
            self.assertNotEqual(r3.returncode, 0, f"{label} must fail")
            self.assertEqual(r3.stdout, "", f"{label} must not emit stdout")

        # 4. Hang waiting for reply 2 after written:true -> bounded timeout, non-zero
        env4, _ = self._wire_env({
            "mode": "hang_resp2", "sleep": 8.0, "read_ack": True,
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "wait"}},
        }, timeout_env="0.35")
        t0 = time.monotonic()
        r4 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env4, self._stop_payload(), timeout=5)
        self.assertNotEqual(r4.returncode, 0)
        self.assertLess(time.monotonic() - t0, 3.0)

        # 5. Truncated reply 2 (no newline) -> non-zero
        env5, _ = self._wire_env({
            "mode": "raw_eof_resp2", "read_ack": True,
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "eof2"}},
            "raw2": '{"version":1,"ok":true,"confirmed":true}',
        }, timeout_env="2.0")
        r5 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env5, self._stop_payload())
        self.assertNotEqual(r5.returncode, 0)

        # 6. Oversized reply 1 (> 4 MiB) -> rejected without emitting stdout
        env6, _ = self._wire_env({"mode": "oversized_resp1"}, timeout_env="5.0")
        r6 = run_cmd([str(ADAPTER), "hook", "SessionStart"], self.wd, env6, json.dumps({
            "hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.wd),
        }))
        self.assertNotEqual(r6.returncode, 0)
        self.assertEqual(r6.stdout, "")

    def test_large_frame_write_unread_pipe_times_out_and_kills_descendant(self):
        gc_pid_file = self.tmp / "gc-write.pid"
        env, _ = self._wire_env({
            "mode": "unread_stdin_hang", "sleep": 15.0,
            "spawn_grandchild": True, "gc_pid_file": str(gc_pid_file),
        }, timeout_env="0.35")
        big_payload = json.dumps({
            "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": str(self.wd),
            "tool_name": "Bash", "tool_input": {"command": "echo " + ("Z" * 260_000)},
        })
        t0 = time.monotonic()
        r = run_cmd([str(ADAPTER), "hook", "PreToolUse"], self.wd, env, big_payload, timeout=5)
        elapsed = time.monotonic() - t0
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(r.stdout, "")
        self.assertLess(elapsed, 3.0, f"large unread pipe write took too long: {elapsed:.2f}s")
        if os.name == "posix" and gc_pid_file.is_file():
            pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
            self._assert_pid_dead(pid)

    def test_descendant_inheriting_pipes_exits_bounded_and_kills_group(self):
        for label, parent_early, partial in (
            ("parent-alive", False, False),
            ("parent-exits-early-partial", True, True),
        ):
            gc_pid_file = self.tmp / f"gc-{label}.pid"
            env, _ = self._wire_env({
                "mode": "descendant_holds_pipes_timeout", "sleep": 15.0,
                "parent_exits_early": parent_early, "partial": partial,
                "gc_pid_file": str(gc_pid_file),
            }, timeout_env="0.35")
            t0 = time.monotonic()
            r = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env, self._stop_payload(), timeout=5)
            elapsed = time.monotonic() - t0
            self.assertNotEqual(r.returncode, 0, label)
            self.assertEqual(r.stdout, "", label)
            self.assertLess(elapsed, 3.0, f"{label} hung for {elapsed:.2f}s")
            if os.name == "posix" and gc_pid_file.is_file():
                pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
                self._assert_pid_dead(pid)

    def test_abnormal_frames_nan_wrong_types_and_oversized_resp2_never_confirm(self):
        # 1. NaN / Infinity in hook stdin and setup stdin must be rejected.
        env_plain = make_env(self.home)
        for bad_in in (
            '{"hook_event_name":"SessionStart","session_id":"s1","x":NaN}',
            '{"hook_event_name":"SessionStart","session_id":"s1","x":Infinity}',
            '{"hook_event_name":"SessionStart","session_id":"s1","x":-Infinity}',
        ):
            r = run_cmd([str(ADAPTER), "hook", "SessionStart"], self.wd, env_plain, bad_in)
            self.assertNotEqual(r.returncode, 0, bad_in)
            self.assertEqual(r.stdout, "")

        # 2. NaN / Infinity / wrong types in resp1 must NOT write stdout or send written:true.
        bad_resp1_raws = [
            '{"version":1,"ok":true,"ack":true,"reply":{"kind":"continue","reason":"x"},"n":NaN}\n',
            '{"version":1,"ok":true,"ack":true,"reply":{"kind":"continue","reason":"x"},"n":Infinity}\n',
            '{"version":1,"ok":true,"ack":true,"reply":{"kind":"continue","reason":"x"},"n":-Infinity}\n',
            '{"version":1.0,"ok":true,"ack":true,"reply":{"kind":"continue","reason":"x"}}\n',
            '{"version":1,"ok":1,"ack":true,"reply":{"kind":"continue","reason":"x"}}\n',
            '{"version":1,"ok":true,"ack":1,"reply":{"kind":"continue","reason":"x"}}\n',
            '{"version":1,"ok":true,"ack":"true","reply":{"kind":"continue","reason":"x"}}\n',
            '{"version":1,"ok":true,"ack":true,"reply":"nothing"}\n',
            '{"version":1,"ok":true,"ack":true,"reply":[]}\n',
            '{"version":1,"ok":true,"ack":true,"reply":{"kind":"continue","reason":123}}\n',
            '{"version":1,"ok":true,"ack":true,"reply":{"kind":"continue","reason":null}}\n',
            '{"version":1,"ok":false,"message":123}\n',
        ]
        for raw in bad_resp1_raws:
            env, ev_log = self._wire_env({"mode": "raw_eof_resp1", "raw": raw}, timeout_env="2.0")
            r = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env, self._stop_payload())
            self.assertNotEqual(r.returncode, 0, f"bad resp1 must fail: {raw!r}")
            self.assertEqual(r.stdout, "", f"bad resp1 must not write stdout: {raw!r}")
            for ev in self._events(ev_log):
                if ev["event"] == "got_ack":
                    self.assertIs(ev["msg"]["written"], False, raw)

        # 3. NaN / wrong confirmed type / oversized in resp2 must return non-zero.
        for raw2 in (
            '{"version":1,"ok":true,"confirmed":true,"n":NaN}\n',
            '{"version":1,"ok":true,"confirmed":1}\n',
            '{"version":1,"ok":true,"confirmed":"true"}\n',
            '{"version":1,"ok":false,"message":99}\n',
        ):
            env, _ = self._wire_env({
                "mode": "raw_eof_resp2", "read_ack": True, "raw2": raw2,
                "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "ok"}},
            }, timeout_env="2.0")
            r = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env, self._stop_payload())
            self.assertNotEqual(r.returncode, 0, f"bad resp2 must fail: {raw2!r}")

        env_big2, _ = self._wire_env({
            "mode": "oversized_resp2", "read_ack": True,
            "resp1": {"version": 1, "ok": True, "ack": True, "reply": {"kind": "continue", "reason": "ok"}},
        }, timeout_env="5.0")
        r_big2 = run_cmd([str(ADAPTER), "hook", "Stop"], self.wd, env_big2, self._stop_payload())
        self.assertNotEqual(r_big2.returncode, 0)

    def _assert_pid_dead(self, pid: int) -> None:
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            except PermissionError:
                return
            time.sleep(0.03)
        self.fail(f"grandchild pid {pid} survived timeout kill")


if __name__ == "__main__":
    unittest.main()
