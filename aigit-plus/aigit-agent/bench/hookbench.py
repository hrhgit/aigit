#!/usr/bin/env python3
"""Time aigit-agent hooks per tool call across built-in hosts and external adapters.

usage:
  hookbench.py <bin_dir> <out.json> [--host claude|codex|agy|dsh|demo|claude-code]
               [--program ABS_PATH] [--demo-program ABS_PATH] [--claude-code-program ABS_PATH]
               [--entry CMD_TEMPLATE] [--compare-host HOST] [--compare-bin-dir DIR]
               [--compare-entry CMD_TEMPLATE] [--compare-program ABS_PATH]
               [--subagent] [--files N,...] [--words N,...] [--reps N] [--warmup N]
               [--rounds N] [--order alternate|fixed] [--modes lib,no_lib]
"""
import argparse, json, math, os, shlex, shutil, statistics, sys, tempfile, time

_THIS_DIR = os.path.dirname(os.path.abspath(__file__))
if _THIS_DIR not in sys.path:
    sys.path.insert(0, _THIS_DIR)

from hookbench_procs import (  # noqa: E402
    BenchFailure, BenchUsageError, BUNDLED_ADAPTERS, EXTERNAL_HOSTS, append_text,
    assert_non_short_circuit_procs, assert_short_circuit_procs, collect_environment,
    count_via_shims, count_via_strace, diff_procs, exe_name, make_env, make_sysbin,
    parse_json_obj, parse_strace_execve, prepare_side_runtime, probe_strace,
    proc_dict, run, validate_bin_dir, validate_executable, verify_short_circuit_cmd,
)
from hookbench_subagent import (  # noqa: E402
    SUBAGENT_HOSTS, SUBAGENT_METRICS, run_subagent_phase,
    setup_claude_transcript, verify_subagent_lineage_parity,
)

ALL_HOSTS = EXTERNAL_HOSTS
BASE_METRICS = ('pre_tool', 'post_edit', 'post_read')
DEFAULT_ENTRY = '{bin_dir}/aigit-agent hook {host} {event}'
TIMING_SCOPE = 'end_to_end_hook_wall_ms_excluding_verify_and_model_wait'
SIMULATION_NOTE = (
    'Offline synthetic hook JSON payloads in isolated temporary repositories; '
    'measures hook/adapter/base/CLI overhead only, NOT a real host client process.'
)
HOST_SPECS = {
    'claude':      {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'claude-code': {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'codex':       {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'agy':         {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'dsh':         {'session_start': 'agent/created', 'pre_tool': 'tools/pre-execute', 'post_edit': 'tools/post-execute', 'post_read': 'tools/post-execute'},
    'demo':        {'session_start': 'session_start', 'pre_tool': 'before_tool', 'post_edit': 'after_tool', 'post_read': 'after_tool'},
}


def build_payload(host, kind, w, file_path, transcript_path='/dev/null'):
    event = HOST_SPECS[host][kind]
    if host in ('claude', 'claude-code', 'codex'):
        p = {'session_id': 's1', 'transcript_path': transcript_path, 'cwd': w, 'hook_event_name': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind == 'pre_tool':
            p.update(tool_name='Edit', tool_input={'file_path': file_path})
        elif kind == 'post_edit':
            p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
        elif kind == 'post_read':
            tool = 'Read' if host in ('claude', 'claude-code') else 'read_file'
            p.update(tool_name=tool, tool_input={'file_path': file_path}, tool_response={'success': True})
        return event, p
    if host == 'agy':
        p = {'conversationId': 's1', 'rootConversationId': 's1', 'cwd': w, 'hookEventName': event}
        if kind in ('pre_tool', 'post_edit'):
            p['toolCall'] = {'id': 'c1', 'name': 'edit_file', 'args': {'Path': file_path}}
            if kind == 'post_edit':
                p.update(result='ok', error='')
        elif kind == 'post_read':
            p['toolCall'] = {'id': 'c2', 'name': 'read_file', 'args': {'Path': file_path}}
            p.update(result='Showing lines 1-20 of 20\n', error='')
        return event, p
    if host == 'dsh':
        p = {'session_id': 's1', 'cwd': w, 'hook': event, 'dsh_event': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind in ('pre_tool', 'post_edit'):
            p.update(tool_name='edit', tool_input={'file_path': file_path})
            if kind == 'post_edit':
                p['tool_result'] = {'is_error': False}
        elif kind == 'post_read':
            p.update(tool_name='read', tool_input={'file_path': file_path}, tool_result={'is_error': False})
        return event, p
    p = {'hook': event, 'session': 's1', 'cwd': w}
    if kind == 'session_start':
        p['source'] = 'startup'
    elif kind == 'pre_tool':
        p.update(tool_name='edit', tool_input={'path': file_path})
    elif kind in ('post_edit', 'post_read'):
        p.update(tool_name=('edit' if kind == 'post_edit' else 'read'), tool_input={'path': file_path}, ok=True)
    return event, p


def entry_cmd(template, bin_dir, host, event, cwd, program=None):
    if host in EXTERNAL_HOSTS and template is None:
        return [program, 'hook', event]
    if template is None or template == DEFAULT_ENTRY:
        return [os.path.join(bin_dir, exe_name('aigit-agent')), 'hook', host, event]
    tokens = shlex.split(template)
    if not tokens:
        raise BenchUsageError('entry command template must not be empty')
    fields = {'bin_dir': bin_dir, 'host': host, 'event': event, 'cwd': cwd, 'program': program or ''}
    return [tok.format(**fields) for tok in tokens]


def is_agent_entry(cmd):
    return os.path.basename(cmd[0]).lower() in ('aigit-agent', 'aigit-agent.exe')


def assert_context_reply(host, obj, expected_event, ctx):
    if host in ('claude', 'claude-code', 'codex'):
        hso = obj.get('hookSpecificOutput')
        ok = isinstance(hso, dict) and hso.get('hookEventName') == expected_event and bool(str(hso.get('additionalContext') or '').strip())
    elif host == 'agy':
        steps = obj.get('injectSteps')
        msg = steps[0].get('systemMessage', {}).get('systemMessage') if isinstance(steps, list) and steps and isinstance(steps[0], dict) else None
        ok = isinstance(msg, str) and bool(msg.strip())
    else:
        ok = obj.get('action') == 'context' and bool(str(obj.get('text') or '').strip())
    if not ok:
        raise BenchFailure(f'{ctx}: unexpected context reply: {obj!r}')


def verify_hook_result(host, kind, res, allow_context=False):
    ctx = f'{host}/{kind}'
    if res.returncode != 0:
        raise BenchFailure(f'{ctx}: exited {res.returncode}; stderr={res.stderr.strip()[:300]!r}')
    if res.stderr.strip():
        raise BenchFailure(f'{ctx}: unexpected stderr: {res.stderr.strip()[:300]!r}')
    out = res.stdout.strip()
    if kind == 'session_start':
        if not out:
            raise BenchFailure(f'{ctx}: expected opening context output, got empty stdout')
        assert_context_reply(host, parse_json_obj(out, ctx), 'SessionStart', ctx)
        return True
    if kind == 'pre_tool':
        if host == 'agy':
            if parse_json_obj(out, ctx) != {'decision': 'allow'}:
                raise BenchFailure(f'{ctx}: expected {{"decision":"allow"}}, got {out[:240]!r}')
        elif out:
            raise BenchFailure(f'{ctx}: expected empty stdout for BeforeTool short-circuit, got {out[:240]!r}')
        return False
    if host == 'agy':
        if parse_json_obj(out, ctx) != {}:
            raise BenchFailure(f'{ctx}: expected {{}} for agy {kind}, got {out[:240]!r}')
        return False
    if not out:
        return False
    if not allow_context:
        raise BenchFailure(f'{ctx}: unexpected stdout when no context expected: {out[:240]!r}')
    assert_context_reply(host, parse_json_obj(out, ctx), 'PostToolUse', ctx)
    return True


def scene(root, bins, env, nfiles, nwords, demo_program=None, host_register=None):
    base = tempfile.mkdtemp(dir=root)
    repo = os.path.join(base, 'repo')
    os.makedirs(os.path.join(repo, 'src'))
    for gargs in (['git', 'init', '-q', '-b', 'main'], ['git', 'config', 'user.name', 't'], ['git', 'config', 'user.email', 't@e']):
        run(gargs, repo, env)
    for i in range(nfiles):
        with open(os.path.join(repo, 'src', f'm{i}.txt'), 'w', encoding='utf-8') as fh:
            fh.write(f'line {i}\n' * 20)
    run(['git', 'add', '.'], repo, env)
    run(['git', 'commit', '-qm', 'init'], repo, env)
    aigit_bin = os.path.join(bins, exe_name('aigit'))
    run([aigit_bin, 'init'], repo, env)
    reg = host_register or (('demo', demo_program) if demo_program is not None else None)
    if reg is not None:
        run(['git', 'config', '--local', f'aigit-agent.host.{reg[0]}.path', reg[1]], repo, env)
    run([aigit_bin, 'connect', '../w'], repo, env)
    w = os.path.join(base, 'w')
    for i in range(nwords):
        run([aigit_bin, '-C', w, 'agent', 'tell', '--key', f'k{i}', '--path', f'src/m{(i + 1) % nfiles}.txt', '--text', f'note {i}'], w, env)
    return w


def stats(xs, procs, short_circuit_check=None, round_medians=None):
    xs = sorted(xs)
    pct = lambda q: round(xs[max(0, min(len(xs) - 1, math.ceil(len(xs) * q) - 1))], 1)
    out = {
        'samples': len(xs), 'failed_samples': 0,
        'median_ms': round(statistics.median(xs), 1), 'p90_ms': pct(0.90), 'p95_ms': pct(0.95), 'max_ms': round(xs[-1], 1),
        'procs': procs,
    }
    if round_medians is not None:
        out['round_medians_ms'] = round_medians
    if short_circuit_check is not None:
        out['short_circuit_check'] = short_circuit_check
    return out


def count_payload_procs(
    spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir,
    kind, event, body, w, allow_ctx, git_mode, verify_fn,
):
    host, payload = spec['host'], json.dumps(body)
    cmd_bins = entry_cmd(spec['entry'], bins, host, event, w, spec['program'])
    entry_is_agent = is_agent_entry(cmd_bins)
    ext_real = os.path.realpath(spec['program']) if spec['program'] else None
    if strace_bin:
        env = make_env(bins, home, sysbin=sysbin, tmp_dir=tmp_dir, git_mode=git_mode)
        return count_via_strace(strace_bin, cmd_bins, w, env, payload, host, kind, allow_ctx, entry_is_agent, ext_real, os.path.join(home, f'strace-{kind}.log'), verify_fn)
    if count_bins:
        cmd_cnt = entry_cmd(spec['entry'], count_bins, host, event, w, spec['program'])
        return count_via_shims(cmd_cnt, count_bins, strace_err, sysbin, home, tmp_dir, w, payload, host, kind, allow_ctx, entry_is_agent, git_mode, verify_fn)
    return proc_dict(
        False, None, '; '.join(r for r in (strace_err, shim_err) if r) or 'process counting unavailable',
        entry_is_agent=entry_is_agent,
    )


def verify_scene_state(bins, env, host, w, nfiles, nwords, delivered_ctx, expected_versions):
    aigit_bin = os.path.join(bins, exe_name('aigit'))
    res = run([aigit_bin, '-C', w, 'agent', 'status', '--json'], w, env)
    st = parse_json_obj(res.stdout, f'{host}/agent status')
    if st.get('ok') is not True:
        raise BenchFailure(f'{host}: aigit agent status returned ok={st.get("ok")!r}')
    w_real = os.path.realpath(w)
    entry = next((d for d in st.get('dirs', []) if isinstance(d, dict) and os.path.realpath(d.get('dir', '')) == w_real), None)
    if entry is None or entry.get('session') != 's1':
        raise BenchFailure(f'{host}: missing workdir or session mismatch in status: {entry!r}')
    for k in ('request_error', 'read_error', 'wrote_error', 'unconfirmed', 'rejected'):
        if entry.get(k) is not None:
            raise BenchFailure(f'{host}: status reported {k}={entry.get(k)!r}')
    if entry.get('alarms'):
        raise BenchFailure(f'{host}: status reported alarms={entry.get("alarms")!r}')
    for field in ('wrote', 'read'):
        if 'src/m0.txt' not in (entry.get(field) or []):
            raise BenchFailure(f'{host}: src/m0.txt missing from status.{field}: {entry.get(field)!r}')
    held_keys = {h.get('key') for h in (entry.get('held') or []) if isinstance(h, dict)}
    if nwords == 0 and held_keys:
        raise BenchFailure(f'{host}: expected empty held list when words=0, got {entry.get("held")!r}')
    m0_keys = {f'k{i}' for i in range(nwords) if (i + 1) % nfiles == 0}
    if m0_keys and host != 'agy':
        if not delivered_ctx:
            raise BenchFailure(f'{host}: expected note delivery context on src/m0.txt (files={nfiles}, words={nwords})')
        still_held = sorted(m0_keys & held_keys)
        if still_held:
            raise BenchFailure(f'{host}: src/m0.txt notes still held (unsettled delivery/no ack): {still_held!r}')

    # Verify center recorded every timed/warmed/counted edit under the expected host (no swallowed publish or host bypass).
    cst = parse_json_obj(run([aigit_bin, '-C', w, 'status', '--json'], w, env).stdout, f'{host}/aigit status')
    if cst.get('ok') is not True:
        raise BenchFailure(f'{host}: aigit status returned ok={cst.get("ok")!r}')
    unpub = cst.get('unpublished') or {}
    if unpub.get('files', 0) != 0 or unpub.get('commits', 0) != 0:
        raise BenchFailure(f'{host}: unexpected unpublished edits remaining: {unpub!r}')
    inner = cst.get('status') if isinstance(cst.get('status'), dict) else {}
    versions = inner.get('versions')
    if versions != expected_versions:
        raise BenchFailure(f'{host}: expected {expected_versions} published versions, got {versions!r} (possible swallowed edit/publish)')
    who_agent = ((inner.get('change') or {}).get('who') or {}).get('agent')
    if not (isinstance(who_agent, str) and who_agent.startswith(f'{host}/')):
        raise BenchFailure(f'{host}: expected change who.agent prefix {host}/, got {who_agent!r} (adapter path may have been bypassed)')


def run_entry(root, spec, rt, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, reps, warmup, subagent=False, git_mode=None):
    label, host = spec['label'], spec['host']
    bins, count_bins, shim_err, trap_bins = rt['bins'], rt['count_bins'], rt['shim_err'], rt['trap_bins']
    home, tmp_dir = (os.path.join(root, f'{p}-{label}') for p in ('home', 'tmp'))
    os.makedirs(home, exist_ok=True)
    os.makedirs(tmp_dir, exist_ok=True)
    env = make_env(bins, home, sysbin=sysbin, tmp_dir=tmp_dir, git_mode=git_mode)

    rows, raw_rows = [], []
    for nf in files_list:
        for nw in words_list:
            tp = setup_claude_transcript(home, f'f{nf}-w{nw}', reps, warmup) if subagent else '/dev/null'
            reg = (host, spec['program']) if host in EXTERNAL_HOSTS and spec['program'] else None
            w = scene(root, bins, env, nf, nw, host_register=reg)
            f, allow_ctx, delivered_ctx = os.path.join(w, 'src', 'm0.txt'), nw > 0, False

            def invoke(kind, allow_c=False):
                ev, body = build_payload(host, kind, w, f, transcript_path=tp)
                cmd = entry_cmd(spec['entry'], bins, host, ev, w, spec['program'])
                t0 = time.perf_counter()
                res = run(cmd, w, env, json.dumps(body), check=False)
                ms = (time.perf_counter() - t0) * 1000.0
                return ms, verify_hook_result(host, kind, res, allow_context=allow_c)

            invoke('session_start', allow_c=True)
            for i in range(warmup):
                invoke('pre_tool')
                append_text(f, f'warm {i}\n')
                delivered_ctx |= invoke('post_edit', allow_ctx)[1] | invoke('post_read', allow_ctx)[1]
            pre, post_e, post_r = [], [], []
            for i in range(reps):
                pre.append(invoke('pre_tool')[0])
                append_text(f, f'edit {i}\n')
                ms_e, d1 = invoke('post_edit', allow_ctx)
                ms_r, d2 = invoke('post_read', allow_ctx)
                post_e.append(ms_e)
                post_r.append(ms_r)
                delivered_ctx |= d1 | d2

            sc_ev, sc_body = build_payload(host, 'pre_tool', w, f, transcript_path=tp)
            sc_cmd = entry_cmd(spec['entry'], bins, host, sc_ev, w, spec['program'])
            sc = verify_short_circuit_cmd(root, host, 'pre_tool', sc_cmd, sc_body, trap_bins, sysbin_no_git, home, tmp_dir, w, git_mode, verify_hook_result)

            def cnt(kind, allow_c):
                ev, body = build_payload(host, kind, w, f, transcript_path=tp)
                return count_payload_procs(spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir, kind, ev, body, w, allow_c, git_mode, verify_hook_result)

            p_pre = cnt('pre_tool', False)
            append_text(f, 'count\n')
            p_edit = cnt('post_edit', allow_ctx)
            p_read = cnt('post_read', allow_ctx)
            assert_short_circuit_procs(host, 'pre_tool', p_pre)
            assert_non_short_circuit_procs(host, 'post_edit', p_edit)
            assert_non_short_circuit_procs(host, 'post_read', p_read)

            row = {'files': nf, 'words': nw, 'pre_tool': stats(pre, p_pre, short_circuit_check=sc), 'post_edit': stats(post_e, p_edit), 'post_read': stats(post_r, p_read)}
            raw_map = {'pre_tool': pre, 'post_edit': post_e, 'post_read': post_r}
            sub_invoke = None
            if subagent:
                sub_metrics, sub_raw, sub_invoke = run_subagent_phase(
                    root, spec, bins, env, count_bins, shim_err, strace_bin, strace_err,
                    trap_bins, sysbin, sysbin_no_git, home, tmp_dir, w, f, tp, allow_ctx,
                    reps, warmup, git_mode, entry_cmd, count_payload_procs, assert_context_reply, stats,
                )
                row.update(sub_metrics)
                raw_map.update(sub_raw)
            expected_versions = (warmup + reps + 1) + ((4 + 2 * (warmup + reps)) if subagent else 0)
            verify_scene_state(bins, env, host, w, nf, nw, delivered_ctx, expected_versions)
            if subagent:
                row['subagent_parity_check'] = verify_subagent_lineage_parity(
                    bins, env, host, w, f, sub_invoke, reps,
                )
            print(json.dumps({'label': label, 'host': host, 'git_mode': git_mode or 'env', **row}), flush=True)
            rows.append(row)
            raw_rows.append(raw_map)
    return rows, raw_rows


def active_metrics(subagent):
    return BASE_METRICS + (SUBAGENT_METRICS if subagent else ())


def compare_rows(current, baseline, metric_keys):
    diffs = []
    for cur, base in zip(current, baseline):
        entry = {'files': cur['files'], 'words': cur['words']}
        for metric in metric_keys:
            c, b = cur[metric], base[metric]
            med_d, p95_d = round(c['median_ms'] - b['median_ms'], 1), round(c['p95_ms'] - b['p95_ms'], 1)
            entry[metric] = {
                'median_ms_diff': med_d, 'median_pct': round((med_d / b['median_ms']) * 100.0, 1) if b['median_ms'] else None,
                'p95_ms_diff': p95_d, 'p95_pct': round((p95_d / b['p95_ms']) * 100.0, 1) if b['p95_ms'] else None,
                'procs_diff': diff_procs(c['procs'], b['procs']),
            }
        diffs.append(entry)
    return diffs


def aggregate_rounds(round_rows_list, round_raw_list, metric_keys, subagent):
    if len(round_rows_list) == 1:
        return round_rows_list[0]
    agg = []
    for idx in range(len(round_rows_list[0])):
        first = round_rows_list[0][idx]
        row = {'files': first['files'], 'words': first['words']}
        for metric in metric_keys:
            all_xs = [x for r_raw in round_raw_list for x in r_raw[idx][metric]]
            r_meds = [r_rows[idx][metric]['median_ms'] for r_rows in round_rows_list]
            procs_all = [r_rows[idx][metric]['procs'] for r_rows in round_rows_list]
            procs = dict(procs_all[0])
            consistent = all(p == procs_all[0] for p in procs_all)
            procs['consistent_across_rounds'] = consistent
            if not consistent:
                procs['round_values'] = [
                    {k: p.get(k) for k in ('available', 'aigit_agent', 'extra_base', 'aigit', 'git', 'total')}
                    for p in procs_all
                ]
            sc = first[metric].get('short_circuit_check')
            row[metric] = stats(all_xs, procs, short_circuit_check=sc, round_medians=r_meds)
        if subagent:
            row['subagent_parity_check'] = first['subagent_parity_check']
        agg.append(row)
    return agg


def run_mode(root, mode_label, git_mode, current, baseline, runtimes, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args):
    mkeys = active_metrics(args.subagent)
    cur_rr, cur_raw, base_rr, base_raw, orders = [], [], [], [], []
    for r in range(args.rounds):
        rroot = os.path.join(root, f'mode-{mode_label}-r{r}')
        os.makedirs(rroot, exist_ok=True)
        order = ['current'] if baseline is None else (['baseline', 'current'] if (args.order == 'alternate' and r % 2 == 1) else ['current', 'baseline'])
        orders.append(order)
        res_map = {}
        for side in order:
            spec = current if side == 'current' else baseline
            res_map[side] = run_entry(rroot, spec, runtimes[side], sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args.reps, args.warmup, subagent=args.subagent, git_mode=git_mode)
        cur_rr.append(res_map['current'][0])
        cur_raw.append(res_map['current'][1])
        if baseline is not None:
            base_rr.append(res_map['baseline'][0])
            base_raw.append(res_map['baseline'][1])
    agg_cur = aggregate_rounds(cur_rr, cur_raw, mkeys, args.subagent)
    out = {'git_mode': mode_label, 'rounds': args.rounds, 'order': args.order, 'round_orders': orders, 'rows': agg_cur}
    if args.rounds > 1:
        out['per_round'] = [{'round': i + 1, 'order': orders[i], 'rows': cur_rr[i]} for i in range(args.rounds)]
    if baseline is not None:
        agg_base = aggregate_rounds(base_rr, base_raw, mkeys, args.subagent)
        cmp_obj = {'bin_dir': baseline['bin_dir'], 'host': baseline['host'], 'entry': entry_display(baseline), 'rows': agg_base, 'delta': compare_rows(agg_cur, agg_base, mkeys)}
        if baseline.get('legacy_builtin'):
            cmp_obj['legacy_builtin'] = True
        if baseline['program']:
            cmp_obj['program'] = baseline['program']
        if args.rounds > 1:
            cmp_obj['per_round'] = [{'round': i + 1, 'order': orders[i], 'rows': base_rr[i]} for i in range(args.rounds)]
        out['compare'] = cmp_obj
    return out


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


def entry_display(spec):
    return spec['entry'] if spec['entry'] is not None else f'{spec["program"]} hook {{event}}'


def write_report(path, obj):
    os.makedirs(os.path.dirname(os.path.abspath(path)) or '.', exist_ok=True)
    with open(path, 'w', encoding='utf-8') as fh:
        json.dump(obj, fh, indent=1, ensure_ascii=False)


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
