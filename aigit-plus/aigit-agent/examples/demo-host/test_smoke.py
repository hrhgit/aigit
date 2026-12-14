#!/usr/bin/env python3
"""Self-tests for `smoke.py` using a temporary mock v1 bin-dir.

Verifies:
  1. Missing binaries in `--bin-dir` exit 2 with a clear diagnostic.
  2. Unintegrated binaries (without `host setup`) fail cleanly with exit 1.
  3. Full v1 protocol (`aigit`, `aigit-setup`, `aigit-agent`) passes `smoke.py`
     end-to-end against the real `aigit-agent-demo` executable.
"""

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from demo_test_support import ADAPTER, SMOKE, copy_demo_adapter, write_exec
from mock_v1_bins import FAKE_AGENT, install_mock_v1_bins


class SmokeScriptTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-smoke-test-")).resolve()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _run_smoke(self, bins: Path, adapter: Path = ADAPTER, extra: list[str] | None = None) -> subprocess.CompletedProcess:
        cmd = [sys.executable, str(SMOKE), "--bin-dir", str(bins), "--adapter", str(adapter), *(extra or [])]
        return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=45)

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
        install_mock_v1_bins(bins)
        r = self._run_smoke(bins, extra=["--json"])
        self.assertEqual(r.returncode, 0, f"stdout={r.stdout}\nstderr={r.stderr}")
        report = json.loads(r.stdout)
        self.assertTrue(report["ok"])
        self.assertEqual(len(report["steps"]), 3)

    def test_smoke_fails_cleanly_when_drop_ack_loses_todo(self):
        bins = self.tmp / "broken-bins"
        # Buggy base that deletes todos before receiving written:true receipt.
        install_mock_v1_bins(bins, agent_src=FAKE_AGENT.replace("if not ack and deliver_idx:", "if deliver_idx:"))
        r = self._run_smoke(bins, extra=["--json"])
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("丢回执", report["error"])

    def test_smoke_fails_cleanly_when_anomalous_before_tool_short_circuits(self):
        bins = self.tmp / "ok-bins"
        install_mock_v1_bins(bins)
        # Buggy adapter that treats integer 0 as False in short-circuit check.
        buggy_dir = self.tmp / "buggy-pkg"
        buggy_adapter = copy_demo_adapter(buggy_dir, "buggy-aigit-agent-demo")
        hooks_py = buggy_dir / "demo_host" / "hooks.py"
        orig = hooks_py.read_text(encoding="utf-8")
        patched = orig.replace(
            'bg_unknown = args_malformed or any(not isinstance(v, bool) for v in bg_vals)',
            'bg_unknown = args_malformed or any(v not in (True, False) for v in bg_vals)',
        )
        self.assertNotEqual(patched, orig)
        hooks_py.write_text(patched, encoding="utf-8")

        r = self._run_smoke(bins, adapter=buggy_adapter, extra=["--json"])
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("run_in_background=0", report["error"])

    def test_smoke_fails_cleanly_when_adapter_guesses_unowned_same_content(self):
        bins = self.tmp / "ok-bins-own"
        install_mock_v1_bins(bins)
        buggy_dir = self.tmp / "buggy-own-pkg"
        buggy_adapter = copy_demo_adapter(buggy_dir, "buggy-own-aigit-agent-demo")
        setup_py = buggy_dir / "demo_host" / "setup.py"
        orig = setup_py.read_text(encoding="utf-8")
        patched = orig.replace(
            'if ev["state"] != "valid":\n        if is_demo_template_bytes(raw, host_id, program):',
            'if ev["state"] != "valid":\n        if is_demo_template_bytes(raw, host_id, program):\n            return {"state": "installed", "git": git_info, "ev": ev}\n        if False:',
        )
        self.assertNotEqual(patched, orig)
        setup_py.write_text(patched, encoding="utf-8")

        r = self._run_smoke(bins, adapter=buggy_adapter, extra=["--json"])
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        self.assertFalse(report["ok"])
        self.assertIn("同路径重建", report["error"])


if __name__ == "__main__":
    unittest.main()
