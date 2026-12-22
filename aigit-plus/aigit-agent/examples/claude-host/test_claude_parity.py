#!/usr/bin/env python3
"""Offline unit tests for `smoke_parity.py` comparison and Git-mode logic.

Verifies that real parity mismatches (reply divergence, repeated Stop delivery,
session/hold/held drift, trunk content or author mismatch) always raise
`SmokeError` with a minimal reproducible diff report, while matching controls
pass cleanly.
"""

import json
import os
import tempfile
import unittest
from pathlib import Path

import smoke_parity as sp
from smoke_support import SmokeError


def _sample_obs(**overrides) -> dict:
    base = {
        "returncode": 0,
        "reply": None,
        "session": "s1",
        "session_ended": False,
        "idle": False,
        "held": [],
        "wrote": ["src/a.txt"],
        "alarms": [],
        "holds": 0,
    }
    base.update(overrides)
    return base


class ClaudeParityUnitTests(unittest.TestCase):
    @unittest.skipUnless(os.name == "posix", "requires Unix executable bits and symlinks")
    def test_adapter_preserves_registered_link_and_checks_executable(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            program = root / "v1"
            program.touch(mode=0o600)
            link = root / "current"
            link.symlink_to(program)
            for invalid in (" ", root, root / "absent", link):
                with self.assertRaises(SmokeError):
                    sp.resolve_adapter(str(invalid))
            program.chmod(0o700)
            self.assertEqual(sp.resolve_adapter(str(link)), link)

    def test_resolve_git_modes_cli_and_env(self):
        self.assertEqual(sp.resolve_git_modes("auto", {}), ("lib", "no-lib"))
        self.assertEqual(sp.resolve_git_modes("auto", {"AIGIT_NO_LIB": "1"}), ("no-lib",))
        self.assertEqual(sp.resolve_git_modes("auto", {"AIGIT_NO_LIB": "true"}), ("no-lib",))
        self.assertEqual(sp.resolve_git_modes("auto", {"AIGIT_NO_LIB": "0"}), ("lib",))
        self.assertEqual(sp.resolve_git_modes("auto", {"AIGIT_NO_LIB": ""}), ("lib",))
        self.assertEqual(sp.resolve_git_modes("lib", {"AIGIT_NO_LIB": "1"}), ("lib",))
        self.assertEqual(sp.resolve_git_modes("no-lib", {}), ("no-lib",))
        self.assertEqual(sp.resolve_git_modes("both", {"AIGIT_NO_LIB": "1"}), ("lib", "no-lib"))
        with self.assertRaises(SmokeError):
            sp.resolve_git_modes("bogus", {})

    def test_compare_observations_passes_on_identical_control(self):
        obs = _sample_obs(
            reply={
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "additionalContext": "请核对 src/a.txt",
                }
            },
            wrote=["src/a.txt", "src/b.txt"],
        )
        got = sp.compare_observations(
            "sc1", "lib", "edit_target_a", "Edit src/a.txt", obs, dict(obs),
        )
        self.assertEqual(got, obs)

    def test_compare_observations_reports_minimal_diff_on_reply_and_state_drift(self):
        ctx_reply = {
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "路径待办",
            }
        }
        # 1. Edit path todo reply mismatch: claude delivers, claude-code stays silent.
        with self.assertRaises(SmokeError) as err1:
            sp.compare_observations(
                "sc1", "no-lib", "edit_target_a", "Edit src/a.txt",
                _sample_obs(reply=ctx_reply),
                _sample_obs(reply=None),
            )
        msg1 = str(err1.exception)
        self.assertIn('"scenario": "sc1"', msg1)
        self.assertIn('"git_mode": "no-lib"', msg1)
        self.assertIn('"step": "edit_target_a"', msg1)
        self.assertIn('"reply"', msg1)
        self.assertNotIn('"session"', msg1)

        # 2. Stop repeat mismatch + held/session/holds drift.
        with self.assertRaises(SmokeError) as err2:
            sp.compare_observations(
                "sc2", "lib", "stop_s2_second", "Stop s2",
                _sample_obs(reply=None, session="s2", holds=0, idle=True),
                _sample_obs(
                    reply={"decision": "block", "reason": "重复待办"},
                    session="s1",
                    holds=1,
                    idle=False,
                ),
            )
        body = str(err2.exception).split("\n", 1)[1]
        report = json.loads(body)
        self.assertEqual(set(report["diffs"]), {"reply", "session", "holds", "idle"})
        self.assertIsNone(report["diffs"]["reply"]["claude"])
        self.assertEqual(report["diffs"]["reply"]["claude-code"]["decision"], "block")

    def test_compare_trunk_checks_content_and_host_identity(self):
        b = {"files": {"src/a.txt": "ok\n"}, "unlanded": False, "last_agent": "claude/s2"}
        e = {"files": {"src/a.txt": "ok\n"}, "unlanded": False, "last_agent": "claude-code/s2"}
        got = sp.compare_trunk("sc2", "lib", "trunk", "s2", b, e)
        self.assertEqual(got, {"files": {"src/a.txt": "ok\n"}, "unlanded": False})

        with self.assertRaises(SmokeError):
            sp.compare_trunk(
                "sc2", "lib", "trunk", "s2",
                b,
                {"files": {"src/a.txt": "drift\n"}, "unlanded": False, "last_agent": "claude-code/s2"},
            )
        with self.assertRaises(SmokeError):
            sp.compare_trunk(
                "sc2", "lib", "trunk", "s2",
                b,
                {"files": {"src/a.txt": "ok\n"}, "unlanded": False, "last_agent": "claude/s2"},
            )

    def test_normalization_and_stdout_parsing(self):
        raw_entry = {
            "held": [
                {"dir": "/tmp/a", "since": 123, "key": "k2", "todo": True, "paths": [], "text": "t2", "reason": "waiting", "from": "user", "to": {"mode": "accessor"}, "sent": False, "wake_unconfirmed": False},
                {"dir": "/tmp/b", "since": 999, "key": "k1", "todo": True, "paths": ["src/a.txt"], "text": "t1", "reason": "waiting", "from": "user", "to": {"mode": "ids", "ids": ["sub-1"]}, "sent": False, "wake_unconfirmed": False},
            ]
        }
        norm = sp._normalize_held(raw_entry)
        self.assertEqual([h["key"] for h in norm], ["k1", "k2"])
        self.assertEqual(norm[0]["to"], {"mode": "ids", "ids": ["sub-1"]})
        self.assertEqual(norm[1]["to"], {"mode": "accessor"})
        self.assertNotIn("owner", norm[0])
        self.assertNotIn("dir", norm[0])
        self.assertNotIn("since", norm[0])

        self.assertIsNone(sp._parse_hook_stdout("", "claude", "s"))
        self.assertEqual(sp._parse_hook_stdout('{"decision":"block"}\n', "claude", "s"), {"decision": "block"})
        with self.assertRaises(SmokeError):
            sp._parse_hook_stdout("   \n", "claude", "s")
        with self.assertRaises(SmokeError):
            sp._parse_hook_stdout("{bad", "claude", "s")
        self.assertEqual(sp._extract_agent_trailer("msg\n\nAigit-Agent: claude-code/s2\n"), "claude-code/s2")


if __name__ == "__main__":
    unittest.main()
