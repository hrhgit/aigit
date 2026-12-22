"""Scenario creation, hook timing, and process counting."""

import json
import math
import os
import statistics
import tempfile
import time

from hookbench_procs import (
    EXTERNAL_HOSTS, BenchFailure, append_text, assert_non_short_circuit_procs,
    assert_short_circuit_procs, count_via_shims, count_via_strace,
    exe_name, make_env, parse_json_obj, proc_dict, run,
    verify_short_circuit_cmd,
)
from hookbench_protocol import (
    assert_context_reply, build_payload, entry_cmd, is_agent_entry,
    verify_hook_result,
)
from hookbench_subagent import (
    run_subagent_phase, setup_claude_transcript,
    verify_subagent_lineage_parity,
)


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
        return count_via_shims(cmd_cnt, count_bins, strace_err, sysbin, home, tmp_dir, w, payload, host, kind, allow_ctx, entry_is_agent, git_mode, verify_fn, bins=bins)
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
    # Each scene owns an isolated repository. A subagent can land and close a
    # change during the run, so include closed changes in the publication count.
    history = parse_json_obj(run([aigit_bin, '-C', w, 'ls', '--all', '--json'], w, env).stdout, f'{host}/aigit ls')
    changes = history.get('changes')
    if history.get('ok') is not True or not isinstance(changes, list):
        raise BenchFailure(f'{host}: cannot verify published changes: {history!r}')
    versions = 0
    for change in changes:
        count = change.get('versions')
        if not isinstance(count, int) or count < 1:
            raise BenchFailure(f'{host}: invalid version count: {count!r}')
        versions += count
        who_agent = (change.get('who') or {}).get('agent')
        if not (isinstance(who_agent, str) and who_agent.startswith(f'{host}/')):
            raise BenchFailure(f'{host}: expected change who.agent prefix {host}/, got {who_agent!r} (adapter path may have been bypassed)')
    if versions < expected_versions:
        raise BenchFailure(f'{host}: expected at least {expected_versions} published versions, got {versions!r} (possible swallowed edit/publish)')


def run_entry(root, spec, rt, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, reps, warmup, subagent=False, git_mode=None):
    if rt.get('program') and rt['program'] != spec.get('program'):
        spec = {**spec, 'program': rt['program']}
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
