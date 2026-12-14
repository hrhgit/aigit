#!/usr/bin/env python3
"""Time aigit-agent hooks per tool call across bundled and external adapters.

usage:
  hookbench.py <bin_dir> <out.json> [--host claude|codex|agy|dsh|demo|claude-code]
               [--program ABS_PATH] [--demo-program ABS_PATH] [--claude-code-program ABS_PATH]
               [--entry CMD_TEMPLATE] [--compare-host HOST] [--compare-bin-dir DIR]
               [--compare-entry CMD_TEMPLATE] [--compare-program ABS_PATH]
               [--subagent] [--files N,...] [--words N,...] [--reps N] [--warmup N]
               [--rounds N] [--order alternate|fixed] [--modes lib,no_lib]
"""
import argparse
import os
import shutil
import sys
import tempfile

_THIS_DIR = os.path.dirname(os.path.abspath(__file__))
if _THIS_DIR not in sys.path:
    sys.path.insert(0, _THIS_DIR)

from hookbench_common import ALL_HOSTS, DEFAULT_ENTRY, SIMULATION_NOTE, TIMING_SCOPE
from hookbench_plan import resolve_plan
from hookbench_procs import (
    BUNDLED_ADAPTERS, BenchFailure, BenchUsageError, collect_environment,
    exe_name, make_env, make_sysbin, prepare_side_runtime, probe_strace, run,
)
from hookbench_protocol import build_payload, entry_cmd, is_agent_entry
from hookbench_results import entry_display, run_mode, write_report
from hookbench_run import stats

# Shared with conflict_latency.py and landing_opportunities.py, including file-based imports.
__all__ = (
    'BUNDLED_ADAPTERS', 'DEFAULT_ENTRY', 'build_arg_parser', 'build_payload',
    'entry_cmd', 'exe_name', 'is_agent_entry', 'make_env', 'resolve_plan', 'run', 'stats',
)


def build_arg_parser():
    ap = argparse.ArgumentParser(description='Benchmark standalone host adapters and external aigit-agent hooks.')
    ap.add_argument('bin_dir', help='Directory containing aigit, aigit-agent and the selected bundled host adapter')
    ap.add_argument('out', help='Output JSON report path')
    ap.add_argument('--host', choices=ALL_HOSTS, default='claude')
    ap.add_argument('--program', default=None, help='Absolute path to external host adapter executable (agy, claude, codex, dsh, demo or claude-code)')
    ap.add_argument('--demo-program', default=None, help='Absolute path to external demo host adapter executable')
    ap.add_argument('--claude-code-program', default=None, help='Absolute path to external claude-code adapter executable')
    ap.add_argument('--entry', default=None, help='Custom command template for the current hook entry')
    ap.add_argument('--compare-host', choices=ALL_HOSTS, default=None, help='Baseline host for comparison')
    ap.add_argument('--compare-bin-dir', default=None, help='Baseline bin_dir for comparison')
    ap.add_argument('--compare-entry', default=None, help='Baseline command template for comparison')
    ap.add_argument('--compare-program', default=None, help='Absolute path to baseline external adapter executable')
    ap.add_argument('--compare-legacy-builtin', action='store_true', help='Compare a bundled adapter with its legacy aigit-agent hook in --compare-bin-dir')
    ap.add_argument('--subagent', action='store_true', help='Also benchmark Claude Code subagent hooks and lineage parity')
    ap.add_argument('--files', default='10,2000')
    ap.add_argument('--words', default='0,200')
    ap.add_argument('--reps', type=int, default=30)
    ap.add_argument('--warmup', type=int, default=2)
    ap.add_argument('--rounds', type=int, default=1, help='Independent runs per Git mode (default: 1)')
    ap.add_argument('--order', choices=('alternate', 'fixed'), default='alternate', help='Side order across rounds when comparing')
    ap.add_argument('--modes', default=None, help='Comma-separated Git modes to run (lib,no_lib); omitted inherits env')
    return ap


def main():
    args = build_arg_parser().parse_args()
    try:
        current, baseline, files_list, words_list, modes = resolve_plan(args)
    except BenchUsageError as err:
        sys.stderr.write(f'hookbench: {err}\n')
        return 2
    root = tempfile.mkdtemp(prefix='hookbench-')
    try:
        sysbin, sysbin_no_git = make_sysbin(root, True), make_sysbin(root, False)
        strace_bin, strace_err = probe_strace(root)
        rt_cur = prepare_side_runtime(root, current, strace_bin)
        same_bin = baseline is not None and baseline['bin_dir'] == current['bin_dir']
        runtimes = {'current': rt_cur}
        if baseline is not None:
            runtimes['baseline'] = prepare_side_runtime(root, baseline, strace_bin, shared_bins=(rt_cur['bins'] if same_bin else None))
        proc_method = 'strace' if strace_bin else ('shims' if rt_cur['count_bins'] else None)
        proc_note = '; '.join(x for x in (strace_err, rt_cur['shim_err']) if x) or None
        env_meta = collect_environment(current['bin_dir'], baseline['bin_dir'] if baseline else None)
        report = {
            'ok': True, 'unit': 'ms', 'timing_scope': TIMING_SCOPE, 'simulation_note': SIMULATION_NOTE,
            'environment': env_meta, 'bin_dir': current['bin_dir'], 'host': current['host'],
            'entry': entry_display(current), 'reps': args.reps, 'warmup': args.warmup,
            'rounds': args.rounds, 'order': args.order, 'subagent': args.subagent,
            'proc_method': proc_method,
        }
        if current['program']:
            report['program'] = current['program']
        if proc_note:
            report['proc_note'] = proc_note
        if modes is None:
            env_mode = 'no_lib' if 'AIGIT_NO_LIB' in os.environ else 'lib'
            res = run_mode(root, env_mode, None, current, baseline, runtimes, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args)
            report.update(res)
        else:
            report['modes'] = {
                m: run_mode(root, m, m, current, baseline, runtimes, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args)
                for m in modes
            }
        write_report(args.out, report)
        return 0
    except BenchUsageError as err:
        sys.stderr.write(f'hookbench: {err}\n')
        return 2
    except BenchFailure as err:
        fail = {'ok': False, 'bin_dir': current['bin_dir'], 'host': current['host'], 'entry': entry_display(current), 'error': str(err)}
        if current['program']:
            fail['program'] = current['program']
        write_report(args.out, fail)
        sys.stderr.write(f'hookbench FAILED: {err}\n')
        return 1
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == '__main__':
    sys.exit(main())
