#!/usr/bin/env python3
"""Offline failure and control tests for hookbench.py (bundled claude vs Python claude-code).

Usage:
  HOOKBENCH_BIN_DIR=/path/to/target/debug PYTHONDONTWRITEBYTECODE=1 \
    python3 -m unittest aigit-plus/aigit-agent/bench/test_hookbench.py -v
"""

import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent
HOOKBENCH = BENCH_DIR / 'hookbench.py'
AGENT_DIR = BENCH_DIR.parent
CLAUDE_CODE_ADAPTER = AGENT_DIR / 'examples' / 'claude-host' / 'aigit-agent-claude-code'
CLAUDE_HOST_DIR = AGENT_DIR / 'examples' / 'claude-host'
DEMO_ADAPTER = AGENT_DIR / 'examples' / 'demo-host' / 'aigit-agent-demo'
ALL_METRICS = (
    'pre_tool', 'post_edit', 'post_read',
    'sub_pre_tool', 'sub_post_edit_first', 'sub_post_edit_cached', 'sub_stop',
)


def require_bin_dir() -> Path:
    raw = os.environ.get('HOOKBENCH_BIN_DIR', '').strip()
    if not raw:
        raise RuntimeError('HOOKBENCH_BIN_DIR must point to a directory containing built aigit and aigit-agent')
    p = Path(raw).resolve()
    for name in ('aigit', 'aigit-agent', 'aigit-agent-claude'):
        exe = p / (f'{name}.exe' if os.name == 'nt' else name)
        if not exe.is_file() or not os.access(exe, os.X_OK):
            raise RuntimeError(f'missing executable in HOOKBENCH_BIN_DIR: {exe}')
    return p


def write_exec(path: Path, body: str) -> Path:
    path.write_text(body, encoding='utf-8')
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def run_hb(bin_dir: Path, out_path: Path, extra_args: list[str], *, timeout=180) -> subprocess.CompletedProcess:
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1')
    return subprocess.run(
        [sys.executable, str(HOOKBENCH), str(bin_dir), str(out_path), *extra_args],
        capture_output=True, text=True, encoding='utf-8', errors='replace', env=env, timeout=timeout,
    )


def make_faulty_claude_wrapper(dest_dir: Path, fault_mode: str) -> Path:
    """Create a standalone claude-code wrapper that injects one specific real fault."""
    script = f"""#!/usr/bin/env python3
import io, json, os, subprocess, sys
sys.path.insert(0, {str(CLAUDE_HOST_DIR)!r})
from claude_host import hooks as h

FAULT = {fault_mode!r}
hook_arg = sys.argv[2] if len(sys.argv) > 2 else None
raw = sys.stdin.read()
payload = json.loads(raw)
hook_name = hook_arg or payload.get("hook_event_name")

if FAULT == "no_short_circuit_main" and hook_name == "PreToolUse" and "agent_id" not in payload:
    agent = h.locate_agent_bin() or "aigit-agent"
    r = subprocess.run([agent, "--version"], capture_output=True, text=True)
    sys.exit(r.returncode)

if FAULT == "no_short_circuit_sub" and hook_name == "PreToolUse" and "agent_id" in payload:
    agent = h.locate_agent_bin() or "aigit-agent"
    r = subprocess.run([agent, "--version"], capture_output=True, text=True)
    sys.exit(r.returncode)

if FAULT == "short_circuit_spawns_sh" and hook_name == "PreToolUse" and "agent_id" not in payload:
    subprocess.run(["/bin/sh", "-c", "true"], check=True)
    sys.exit(0)

if FAULT == "stderr_noise" and hook_name == "PostToolUse":
    sys.stderr.write("injected adapter warning\\n")
    sys.stderr.flush()

if FAULT == "skip_sub_publish" and hook_name == "PostToolUse" and payload.get("agent_id") == "sub-rep-0":
    # Swallows a timed subagent edit (fake-fast exit 0 with empty stdout/stderr).
    sys.exit(0)

if FAULT == "skip_main_rep_publish" and hook_name == "PostToolUse" and payload.get("tool_name") == "Edit":
    fp = (payload.get("tool_input") or {{}}).get("file_path") or ""
    if fp and os.path.isfile(fp):
        lines = open(fp, encoding="utf-8").read().splitlines()
        if lines and lines[-1] == "edit 0":
            sys.exit(0)

if FAULT == "drop_first_lineage_only" and hook_name == "PostToolUse" and payload.get("agent_id") == "sub-count-first":
    # Even if an extra git process runs, skipping lineage lookup on sub-count-first must fail session.agents check.
    subprocess.run(["git", "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
    orig_build = h.build_hook_request
    def patched_build_first(hn, pl):
        req, wd, sc, err = orig_build(hn, pl)
        if req and "lookups" in req:
            req.pop("lookups", None)
        return req, wd, sc, err
    h.build_hook_request = patched_build_first

if FAULT == "drop_rep_lineage_only" and hook_name == "PostToolUse" and payload.get("agent_id") == "sub-rep-0":
    orig_build = h.build_hook_request
    def patched_build_rep(hn, pl):
        req, wd, sc, err = orig_build(hn, pl)
        if req and "lookups" in req:
            req.pop("lookups", None)
        return req, wd, sc, err
    h.build_hook_request = patched_build_rep

if FAULT == "wrong_parent_lineage":
    from claude_host import lineage
    lineage.resolve_claude_lineage = lambda pl: {{"parent": "sub-hot"}} if pl.get("agent_id") != "sub-hot" else {{"parent_is_root": True}}

if FAULT == "hardcode_sub_root_lineage":
    from claude_host import lineage
    lineage.resolve_claude_lineage = lambda _pl: {{"parent": "sub-root"}}

if FAULT == "equal_git_on_cached" and hook_name == "PostToolUse" and payload.get("agent_id") == "sub-hot":
    subprocess.run(["git", "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)

if FAULT == "bypass_to_bundled" and hook_name != "PreToolUse":
    adapter = {str(require_bin_dir() / ('aigit-agent-claude.exe' if os.name == 'nt' else 'aigit-agent-claude'))!r}
    r = subprocess.run([adapter, "hook", hook_name], input=raw, text=True)
    sys.exit(r.returncode)

if FAULT == "fake_delivery_no_ack" and hook_name == "PostToolUse":
    # Disables real context delivery on both Edit and Read so the note stays held, while printing fake context on Edit.
    orig_build = h.build_hook_request
    def patched_no_ack(hn, pl):
        req, wd, sc, err = orig_build(hn, pl)
        if req:
            req["replies"]["context"] = False
        return req, wd, sc, err
    h.build_hook_request = patched_no_ack

if FAULT == "drop_lineage":
    # Still runs lookup handshake, but returns null lineage so session.agents records unknown instead of sub-root.
    from claude_host import lineage
    lineage.resolve_claude_lineage = lambda _pl: None

sys.stdin = io.TextIOWrapper(io.BytesIO(raw.encode("utf-8")))
code = h.cmd_hook([hook_arg] if hook_arg else [], lambda: os.path.abspath(sys.argv[0]))
if code == 0 and FAULT == "fake_delivery_no_ack" and hook_name == "PostToolUse" and payload.get("tool_name") == "Edit":
    sys.stdout.write(json.dumps({{"hookSpecificOutput": {{"hookEventName": "PostToolUse", "additionalContext": "fake"}}}}) + "\\n")
sys.exit(code)
"""
    return write_exec(dest_dir / f'faulty-claude-{fault_mode}', script)


class HookbenchTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin_dir = require_bin_dir()

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix='test-hookbench-'))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_sibling_spec_from_file_location_import_compat(self):
        spec = importlib.util.spec_from_file_location('agent_hookbench_compat', HOOKBENCH)
        self.assertIsNotNone(spec)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        ev, body = mod.build_payload('claude', 'post_edit', str(self.tmp), str(self.tmp / 'a.txt'))
        self.assertEqual(ev, 'PostToolUse')
        self.assertEqual(body['tool_name'], 'Edit')
        st = mod.stats([1.0, 2.0, 3.0], None)
        self.assertEqual(st['median_ms'], 2.0)
        env = mod.make_env(str(self.bin_dir), str(self.tmp))
        self.assertIn('AIGIT_EXE', env)

    def test_legacy_builtin_comparison_uses_old_base_entry(self):
        spec = importlib.util.spec_from_file_location('agent_hookbench_legacy', HOOKBENCH)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        current = self.tmp / 'current'
        legacy = self.tmp / 'legacy'
        for directory in (current, legacy):
            directory.mkdir()
            for name in ('aigit', 'aigit-agent'):
                write_exec(directory / name, '#!/bin/sh\nexit 0\n')
        adapter = write_exec(current / 'aigit-agent-agy', '#!/bin/sh\nexit 0\n')
        args = mod.build_arg_parser().parse_args([
            str(current), str(self.tmp / 'report.json'), '--host', 'agy',
            '--compare-bin-dir', str(legacy), '--compare-legacy-builtin',
        ])
        current_spec, baseline, *_ = mod.resolve_plan(args)
        self.assertEqual(current_spec['program'], str(adapter))
        self.assertEqual(baseline['entry'], mod.DEFAULT_ENTRY)
        self.assertIsNone(baseline['program'])
        self.assertTrue(baseline['legacy_builtin'])
        self.assertTrue(mod.is_agent_entry(mod.entry_cmd(
            baseline['entry'], str(legacy), 'agy', 'PostToolUse', str(self.tmp),
        )))

    def test_all_bundled_hosts_use_standalone_programs(self):
        spec = importlib.util.spec_from_file_location('agent_hookbench_hosts', HOOKBENCH)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        self.assertEqual(mod.BUNDLED_ADAPTERS, ('agy', 'claude', 'codex', 'dsh'))
        for host in mod.BUNDLED_ADAPTERS:
            event, payload = mod.build_payload(host, 'pre_tool', str(self.tmp), 'a.txt')
            if host == 'dsh':
                self.assertEqual(event, 'tools/pre-execute')
                self.assertEqual(payload['hook'], event)
                self.assertEqual(payload['dsh_event'], event)
            cmd = mod.entry_cmd(None, str(self.tmp), host, event, str(self.tmp), str(self.tmp / f'aigit-agent-{host}'))
            self.assertEqual(cmd, [str(self.tmp / f'aigit-agent-{host}'), 'hook', event])
            self.assertFalse(mod.is_agent_entry(cmd))

    def test_usage_errors_exit_2(self):
        cases = [
            (['--host', 'claude-code'], 'required'),
            (['--claude-code-program', 'relative/path'], 'absolute'),
            (['--host', 'demo', '--demo-program', str(DEMO_ADAPTER), '--subagent'], '--subagent'),
            (['--host', 'claude', '--modes', 'lib,bogus'], '--modes'),
            (['--host', 'claude', '--modes', 'lib,lib'], '--modes'),
            (['--host', 'claude', '--rounds', '0'], '--rounds'),
            (
                ['--host', 'claude-code', '--claude-code-program', str(CLAUDE_CODE_ADAPTER),
                 '--entry', '{bin_dir}/aigit-agent-claude hook {event}'],
                '--entry',
            ),
        ]
        for flags, needle in cases:
            out = self.tmp / 'usage.json'
            r = run_hb(self.bin_dir, out, flags)
            self.assertEqual(r.returncode, 2, f'flags={flags} stderr={r.stderr}')
            self.assertIn(needle, r.stderr, f'flags={flags} stderr={r.stderr}')

    def test_main_short_circuit_violation_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'no_short_circuit_main')
        out = self.tmp / 'fail-sc-main.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '10', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('short-circuit', rep['error'])

    def test_subagent_short_circuit_violation_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'no_short_circuit_sub')
        out = self.tmp / 'fail-sc-sub.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad), '--subagent',
            '--files', '10', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('sub_pre_tool', rep['error'])

    def test_subagent_lineage_mismatch_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'drop_lineage')
        out = self.tmp / 'fail-lineage.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad), '--subagent',
            '--files', '10', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('lineage mismatch', rep['error'])
        self.assertIn('sub-root', rep['error'])

    def test_stderr_noise_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'stderr_noise')
        out = self.tmp / 'fail-stderr.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '10', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('unexpected stderr', rep['error'])

    def test_swallowed_main_edit_publish_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'skip_main_rep_publish')
        out = self.tmp / 'fail-skip-main-pub.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '1',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('version', rep['error'])

    def test_swallowed_subagent_edit_publish_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'skip_sub_publish')
        out = self.tmp / 'fail-skip-sub-pub.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad), '--subagent',
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('version', rep['error'])

    def test_fake_delivery_without_settlement_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'fake_delivery_no_ack')
        out = self.tmp / 'fail-no-ack.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '4', '--words', '4', '--reps', '1', '--warmup', '1',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('held', rep['error'])

    def test_adapter_bypassing_to_bundled_host_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'bypass_to_bundled')
        out = self.tmp / 'fail-bypass.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('claude-code/', rep['error'])

    def test_skipped_first_subagent_lineage_lookup_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'drop_first_lineage_only')
        out = self.tmp / 'fail-first-lineage.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad), '--subagent',
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('sub-count-first', rep['error'])
        self.assertIn('lineage mismatch', rep['error'])

    def test_skipped_timed_rep_lineage_lookup_fails(self):
        bad = make_faulty_claude_wrapper(self.tmp, 'drop_rep_lineage_only')
        out = self.tmp / 'fail-rep-lineage.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad), '--subagent',
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('sub-rep-0', rep['error'])
        self.assertIn('lineage mismatch', rep['error'])

    def test_wrong_parent_lineage_attribution_fails(self):
        for fault_mode, expected_agent, expected_got in (
            ('wrong_parent_lineage', 'sub-count-first', 'sub-hot'),
            ('hardcode_sub_root_lineage', 'sub-peer', 'sub-root'),
        ):
            with self.subTest(fault_mode=fault_mode):
                bad = make_faulty_claude_wrapper(self.tmp, fault_mode)
                out = self.tmp / f'fail-{fault_mode}.json'
                r = run_hb(self.bin_dir, out, [
                    '--host', 'claude-code', '--program', str(bad), '--subagent',
                    '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
                ])
                self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
                rep = json.loads(out.read_text(encoding='utf-8'))
                self.assertIs(rep['ok'], False)
                self.assertIn(expected_agent, rep['error'])
                self.assertIn('lineage mismatch', rep['error'])
                self.assertIn(expected_got, rep['error'])

    def test_equal_first_and_cached_git_counts_succeed(self):
        adapter = make_faulty_claude_wrapper(self.tmp, 'equal_git_on_cached')
        out = self.tmp / 'ok-equal-git.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(adapter), '--subagent',
            '--modes', 'lib', '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 0, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], True)
        row = rep['modes']['lib']['rows'][0]
        if row['sub_post_edit_first']['procs']['available'] and row['sub_post_edit_cached']['procs']['available']:
            self.assertLessEqual(
                row['sub_post_edit_first']['procs']['git'],
                row['sub_post_edit_cached']['procs']['git'],
            )
        parity = row['subagent_parity_check']
        self.assertEqual(parity['parents']['sub-count-first'], 'sub-root')
        self.assertEqual(parity['parents']['sub-peer'], '')
        self.assertTrue(parity['retained_explicit_to'])
        self.assertTrue(parity['parent_did_not_receive_child_todo'])
        self.assertIn('sub-count-first', parity['checked_agents'])

    def test_short_circuit_unexpected_child_process_fails(self):
        if shutil.which('strace') is None:
            self.skipTest('strace unavailable on host')
        bad = make_faulty_claude_wrapper(self.tmp, 'short_circuit_spawns_sh')
        out = self.tmp / 'fail-sc-sh.json'
        r = run_hb(self.bin_dir, out, [
            '--host', 'claude-code', '--program', str(bad),
            '--files', '4', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 1, f'stdout={r.stdout}\nstderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], False)
        self.assertIn('total', rep['error'])

    def test_proc_counting_edge_cases(self):
        if str(BENCH_DIR) not in sys.path:
            sys.path.insert(0, str(BENCH_DIR))
        import hookbench_procs as hp

        log = '\n'.join([
            '100 execve("/tmp/adapter", ["adapter"], 0x0) = 0',
            '100 execve("/usr/bin/python3", ["python3"], 0x0) = 0',
            '101 execve("/bad/git", ["git"], 0x0) = -1 ENOENT (No such file or directory)',
            '101 execve("/usr/bin/git", ["git", "status"], 0x0 <unfinished ...>',
            '102 execveat(AT_FDCWD, "/bin/aigit", ["aigit"], 0x0, 0) = 0',
            '101 <... execve resumed>) = 0',
            '103 execve("/bin/aigit-agent", ["aigit-agent"], 0x0 <unfinished ...>',
            '103 <... execve resumed>) = -1 EACCES (Permission denied)',
        ])
        all_pids, roles = hp.parse_strace_execve(log, ignore_agent_real='/tmp/adapter')
        self.assertEqual(all_pids, {'100', '101', '102'})
        self.assertEqual(roles['git'], {'101'})
        self.assertEqual(roles['aigit'], {'102'})
        self.assertEqual(roles['aigit_agent'], set())

        # Built-in entry that fails to observe aigit-agent under strace must report unavailable (not 0).
        fake_strace = write_exec(
            self.tmp / 'fake-strace',
            '#!/bin/sh\n'
            'out=""\n'
            'while [ "$#" -gt 0 ]; do\n'
            '  if [ "$1" = "-o" ]; then out="$2"; shift 2; continue; fi\n'
            '  shift\n'
            'done\n'
            'printf \'100 execve("/usr/bin/true", ["true"], 0x0) = 0\\n\' > "$out"\n'
            'exit 0\n',
        )
        p = hp.count_via_strace(
            str(fake_strace), ['/bin/true'], str(self.tmp), dict(os.environ), '{}',
            'claude', 'pre_tool', False, True, None, str(self.tmp / 't.log'),
            lambda *a, **kw: False,
        )
        self.assertIs(p['available'], False)
        self.assertIsNone(p['aigit_agent'])
        self.assertIsNone(p['extra_base'])
        self.assertIn('aigit-agent', p['reason'])

        # Non-short-circuit edit hook with aigit=0 must fail even when aigit_agent=1.
        with self.assertRaises(hp.BenchFailure):
            hp.assert_non_short_circuit_procs('claude', 'post_edit', hp.proc_dict(True, 'strace', None, 1, 0, 0, 0, 1))
        with self.assertRaises(hp.BenchFailure):
            hp.assert_short_circuit_procs('claude-code', 'pre_tool', hp.proc_dict(True, 'strace', None, 0, 0, 0, 0, 2))
        # Unavailable proc counts stay null/unavailable and propagate through diff_procs.
        unavail = hp.proc_dict(False, None, 'strace unavailable')
        dp = hp.diff_procs(unavail, hp.proc_dict(True, 'strace', None, 1, 0, 1, 0, 2))
        self.assertIs(dp['available'], False)
        self.assertIsNone(dp['total_diff'])
        self.assertIn('strace unavailable', dp['reason'])

    def test_demo_shorthand_backwards_compat(self):
        out = self.tmp / 'demo-vs-claude.json'
        r = run_hb(self.bin_dir, out, [
            '--demo-program', str(DEMO_ADAPTER),
            '--files', '10', '--words', '0', '--reps', '1', '--warmup', '0',
        ])
        self.assertEqual(r.returncode, 0, f'stderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], True)
        self.assertEqual(rep['host'], 'demo')
        self.assertEqual(rep['compare']['host'], 'claude')
        self.assertTrue(rep['rows'][0]['pre_tool']['short_circuit_check']['ok'])

    def test_claude_code_vs_bundled_with_subagent_both_modes(self):
        out = self.tmp / 'cc-vs-claude.json'
        r = run_hb(self.bin_dir, out, [
            '--claude-code-program', str(CLAUDE_CODE_ADAPTER), '--subagent',
            '--modes', 'lib,no_lib', '--rounds', '2', '--order', 'alternate',
            '--files', '4', '--words', '0,4', '--reps', '2', '--warmup', '1',
        ], timeout=600)  # 16 isolated scenes including process tracing.
        self.assertEqual(r.returncode, 0, f'stderr={r.stderr}')
        rep = json.loads(out.read_text(encoding='utf-8'))
        self.assertIs(rep['ok'], True)
        self.assertEqual(rep['unit'], 'ms')
        self.assertIn('NOT a real host', rep['simulation_note'])
        self.assertEqual(rep['host'], 'claude-code')
        self.assertTrue(rep['subagent'])
        self.assertEqual(set(rep['modes'].keys()), {'lib', 'no_lib'})

        for mode_name in ('lib', 'no_lib'):
            m = rep['modes'][mode_name]
            self.assertEqual(m['round_orders'], [['current', 'baseline'], ['baseline', 'current']])
            self.assertEqual(m['compare']['host'], 'claude')
            self.assertEqual(len(m['rows']), 2)
            self.assertEqual(len(m['compare']['delta']), 2)
            for row, brow, drow in zip(m['rows'], m['compare']['rows'], m['compare']['delta']):
                for side_row in (row, brow):
                    parity = side_row['subagent_parity_check']
                    self.assertEqual(parity['parents']['sub-count-first'], 'sub-root')
                    self.assertEqual(parity['parents']['sub-peer'], '')
                    self.assertTrue(parity['retained_explicit_to'])
                    self.assertTrue(parity['parent_did_not_receive_child_todo'])
                    self.assertEqual(parity['checked_agents'], ['sub-count-first', 'sub-rep-1', 'sub-handoff'])
                for k in ALL_METRICS:
                    self.assertEqual(row[k]['samples'], 4)
                    self.assertEqual(row[k]['failed_samples'], 0)
                    self.assertEqual(len(row[k]['round_medians_ms']), 2)
                    self.assertIn(k, drow)
                for sc_k in ('pre_tool', 'sub_pre_tool'):
                    self.assertTrue(row[sc_k]['short_circuit_check']['ok'])
                    self.assertTrue(brow[sc_k]['short_circuit_check']['ok'])
                    if row[sc_k]['procs']['available']:
                        self.assertEqual(row[sc_k]['procs']['aigit_agent'], 0)
                        self.assertEqual(row[sc_k]['procs']['extra_base'], 0)
                        self.assertEqual(row[sc_k]['procs']['aigit'], 0)
                        self.assertEqual(row[sc_k]['procs']['git'], 0)
                    if brow[sc_k]['procs']['available']:
                        self.assertEqual(brow[sc_k]['procs']['aigit_agent'], 0)
                        self.assertEqual(brow[sc_k]['procs']['extra_base'], 0)
                        self.assertEqual(brow[sc_k]['procs']['aigit'], 0)
                        self.assertEqual(brow[sc_k]['procs']['git'], 0)


if __name__ == '__main__':
    unittest.main()
