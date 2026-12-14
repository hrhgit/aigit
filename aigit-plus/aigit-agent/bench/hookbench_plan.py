"""Validate benchmark options and select the current and baseline entries."""

import os

from hookbench_common import ALL_HOSTS, DEFAULT_ENTRY
from hookbench_procs import (
    BUNDLED_ADAPTERS, EXTERNAL_HOSTS, BenchUsageError, exe_name,
    validate_bin_dir, validate_executable,
)
from hookbench_protocol import entry_cmd
from hookbench_subagent import SUBAGENT_HOSTS

def parse_int_list(raw, flag, minimum):
    parts = [p.strip() for p in raw.split(',') if p.strip()]
    if not parts:
        raise BenchUsageError(f'{flag} must not be empty')
    try:
        vals = [int(p) for p in parts]
    except ValueError as err:
        raise BenchUsageError(f'{flag} must be comma-separated integers: {raw!r}') from err
    if any(v < minimum for v in vals):
        raise BenchUsageError(f'{flag} values must be >= {minimum}: {vals!r}')
    return vals


def parse_modes(raw):
    if raw is None:
        return None
    parts = [p.strip() for p in raw.split(',') if p.strip()]
    if not parts or any(p not in ('lib', 'no_lib') for p in parts) or len(set(parts)) != len(parts):
        raise BenchUsageError(f'--modes must be a unique comma-separated subset of lib,no_lib: {raw!r}')
    return parts


def resolve_plan(args):
    if args.reps < 1 or args.warmup < 0 or args.rounds < 1:
        raise BenchUsageError('--reps >= 1, --warmup >= 0, and --rounds >= 1 are required')
    files_list, words_list = parse_int_list(args.files, '--files', 1), parse_int_list(args.words, '--words', 0)
    modes = parse_modes(args.modes)
    src = validate_bin_dir(args.bin_dir, 'bin_dir')
    cmp_bin = validate_bin_dir(args.compare_bin_dir, 'compare_bin_dir') if args.compare_bin_dir else src
    if args.compare_legacy_builtin:
        if args.host not in BUNDLED_ADAPTERS:
            raise BenchUsageError('--compare-legacy-builtin is only supported for bundled hosts')
        if not args.compare_bin_dir:
            raise BenchUsageError('--compare-legacy-builtin requires --compare-bin-dir for the old binaries')
        if args.compare_host is not None or args.compare_entry is not None or args.compare_program:
            raise BenchUsageError('--compare-legacy-builtin cannot be combined with --compare-host, --compare-entry or --compare-program')
    demo_prog = validate_executable(args.demo_program, '--demo-program', require_abs=True) if args.demo_program else None
    cc_prog = validate_executable(args.claude_code_program, '--claude-code-program', require_abs=True) if args.claude_code_program else None
    gen_prog = validate_executable(args.program, '--program', require_abs=True) if args.program else None
    cmp_prog = validate_executable(args.compare_program, '--compare-program', require_abs=True) if args.compare_program else None
    if demo_prog and cc_prog and args.compare_host is None:
        raise BenchUsageError('cannot combine --demo-program and --claude-code-program without explicit --host and --compare-host')

    shorthand = ('demo', demo_prog) if demo_prog else (('claude-code', cc_prog) if cc_prog else None)
    if args.compare_host is not None:
        cur_host, cmp_host = args.host, args.compare_host
    elif shorthand is not None and args.host != shorthand[0]:
        if args.entry is not None:
            raise BenchUsageError(f'--entry cannot be combined with shorthand --{shorthand[0]}-program comparison; pass --host or --compare-host')
        cur_host, cmp_host = shorthand[0], args.host
    else:
        cur_host = args.host
        cmp_host = args.host if (args.compare_bin_dir or args.compare_entry or cmp_prog) else None

    def pick_program(host, side):
        if host not in EXTERNAL_HOSTS:
            return None
        if side == 'baseline' and args.compare_legacy_builtin:
            return None
        cand = cmp_prog if side == 'baseline' else gen_prog
        if host in BUNDLED_ADAPTERS and not cand:
            directory = cmp_bin if side == 'baseline' else src
            binary = exe_name(f'aigit-agent-{host}')
            return validate_executable(os.path.join(directory, binary), f'{side}/{binary}')
        cand = cand or (demo_prog if host == 'demo' else cc_prog)
        if not cand:
            raise BenchUsageError(f'--program or --{host}-program (absolute path) is required when benchmarking host {host}')
        return cand

    cur_prog = pick_program(cur_host, 'current')
    base_prog = pick_program(cmp_host, 'baseline') if cmp_host else None
    if demo_prog and 'demo' not in (cur_host, cmp_host):
        raise BenchUsageError('--demo-program is only used when host or compare-host is demo')
    if cc_prog and 'claude-code' not in (cur_host, cmp_host):
        raise BenchUsageError('--claude-code-program is only used when host or compare-host is claude-code')
    if gen_prog and cur_host not in EXTERNAL_HOSTS:
        raise BenchUsageError('--program is only used when current host is an external adapter (agy, claude, codex, dsh, demo or claude-code)')
    if cmp_prog and cmp_host not in EXTERNAL_HOSTS:
        raise BenchUsageError('--compare-program is only used when compare-host is an external adapter')
    for flag, h, entry_tpl, prog in (('--entry', cur_host, args.entry, cur_prog), ('--compare-entry', cmp_host, args.compare_entry, base_prog)):
        if flag == '--compare-entry' and args.compare_legacy_builtin:
            continue
        if h in EXTERNAL_HOSTS and entry_tpl is not None and '{program}' not in entry_tpl and prog not in entry_tpl:
            raise BenchUsageError(f'{flag} for external host {h} must invoke {{program}} (or omit {flag})')
    if args.subagent and any(h not in SUBAGENT_HOSTS for h in (cur_host,) + ((cmp_host,) if cmp_host else ())):
        raise BenchUsageError(f'--subagent is only supported for hosts {SUBAGENT_HOSTS}')

    mk = lambda lbl, bd, h, e, prog: {'label': lbl, 'bin_dir': bd, 'host': h, 'entry': e if e is not None else (None if h in EXTERNAL_HOSTS else DEFAULT_ENTRY), 'program': prog}
    cur = mk('current', src, cur_host, args.entry, cur_prog)
    base = mk('baseline', cmp_bin, cmp_host, args.compare_entry, base_prog) if cmp_host else None
    if args.compare_legacy_builtin:
        base['entry'] = DEFAULT_ENTRY
        base['legacy_builtin'] = True
    return cur, base, files_list, words_list, modes
