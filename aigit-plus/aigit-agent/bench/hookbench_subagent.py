"""Claude Code subagent benchmark & lineage-parity checks shared by built-in and external paths."""

import json, os, time

from hookbench_procs import (
    BenchFailure,
    append_text,
    assert_non_short_circuit_procs,
    assert_short_circuit_procs,
    exe_name,
    parse_json_obj,
    run,
    verify_short_circuit_cmd,
)

SUBAGENT_HOSTS = ('claude', 'claude-code')
SUBAGENT_METRICS = ('sub_pre_tool', 'sub_post_edit_first', 'sub_post_edit_cached', 'sub_stop')
SUBAGENT_EVENTS = {
    'sub_pre_tool': 'PreToolUse',
    'sub_post_edit_first': 'PostToolUse',
    'sub_post_edit_cached': 'PostToolUse',
    'sub_stop': 'SubagentStop',
}


def setup_claude_transcript(home, scene_tag, reps, warmup):
    """Create isolated transcript and agent-<id>.meta.json files for one scene."""
    tdir = os.path.join(home, f'transcripts-{scene_tag}')
    sdir = os.path.join(tdir, 's1', 'subagents')
    os.makedirs(sdir, exist_ok=True)
    tp = os.path.join(tdir, 's1.jsonl')
    with open(tp, 'w', encoding='utf-8') as fh:
        fh.write('')

    def write_meta(agent_id, parent, depth):
        meta = {'parentAgentId': parent, 'spawnDepth': depth}
        with open(os.path.join(sdir, f'agent-{agent_id}.meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)

    write_meta('sub-root', '', 1)
    write_meta('sub-hot', 'sub-root', 2)
    write_meta('sub-count-pre', 'sub-root', 2)
    write_meta('sub-count-first', 'sub-root', 2)
    write_meta('sub-handoff', 'sub-root', 2)
    for i in range(warmup):
        write_meta(f'sub-warm-{i}', 'sub-root', 2)
    for i in range(reps):
        write_meta(f'sub-rep-{i}', 'sub-root', 2)
    return tp


def build_subagent_payload(kind, w, file_path, transcript_path, agent_id, stop_hook_active=False):
    event = SUBAGENT_EVENTS[kind]
    p = {
        'session_id': 's1',
        'transcript_path': transcript_path,
        'cwd': w,
        'hook_event_name': event,
        'agent_id': agent_id,
        'agent_type': 'worker',
    }
    if kind == 'sub_pre_tool':
        p.update(tool_name='Edit', tool_input={'file_path': file_path})
    elif kind in ('sub_post_edit_first', 'sub_post_edit_cached'):
        p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
    elif kind == 'sub_stop':
        p.update(stop_hook_active=stop_hook_active, background_tasks=[])
    return event, p


def verify_subagent_result(host, kind, res, allow_context=False, assert_context_fn=None):
    ctx = f'{host}/{kind}'
    if res.returncode != 0:
        raise BenchFailure(f'{ctx}: exited {res.returncode}; stderr={res.stderr.strip()[:300]!r}')
    if res.stderr.strip():
        raise BenchFailure(f'{ctx}: unexpected stderr: {res.stderr.strip()[:300]!r}')
    out = res.stdout.strip()
    if kind in ('sub_pre_tool', 'sub_stop'):
        if out:
            raise BenchFailure(f'{ctx}: expected empty stdout, got {out[:240]!r}')
        return False
    if not out:
        return False
    if not allow_context:
        raise BenchFailure(f'{ctx}: unexpected stdout when no context expected: {out[:240]!r}')
    assert assert_context_fn is not None
    assert_context_fn(host, parse_json_obj(out, ctx), 'PostToolUse', ctx)
    return True


def verify_subagent_lineage_parity(bins, env, host, w, file_path, invoke_sub):
    """Prove both built-in and external paths resolve nested lineage identically."""
    append_text(file_path, 'handoff-edit\n')
    invoke_sub('sub_post_edit_first', 'sub-handoff', allow_ctx=True)
    aigit_bin = os.path.join(bins, exe_name('aigit'))
    run(
        [aigit_bin, '-C', w, 'agent', 'tell', '--key', 'bench-sub-handoff',
         '--todo', '--path', 'src/m0.txt', '--text', 'lineage parity check'],
        w, env,
    )
    invoke_sub('sub_stop', 'sub-handoff', allow_ctx=False, stop_hook_active=True)
    res = run([aigit_bin, '-C', w, 'agent', 'status', '--json'], w, env)
    st = parse_json_obj(res.stdout, f'{host}/subagent status')
    if st.get('ok') is not True:
        raise BenchFailure(f'{host}/subagent parity: agent status returned ok={st.get("ok")!r}')
    w_real = os.path.realpath(w)
    entry = next((d for d in st.get('dirs', []) if isinstance(d, dict) and os.path.realpath(d.get('dir', '')) == w_real), None)
    if entry is None:
        raise BenchFailure(f'{host}/subagent parity: workdir missing from status')
    if entry.get('unconfirmed') is not None or entry.get('rejected') is not None:
        raise BenchFailure(f'{host}/subagent parity: unexpected unconfirmed={entry.get("unconfirmed")!r} rejected={entry.get("rejected")!r}')
    held = [h for h in (entry.get('held') or []) if isinstance(h, dict) and h.get('key') == 'bench-sub-handoff']
    if len(held) != 1:
        raise BenchFailure(f'{host}/subagent parity: expected 1 handoff todo, got {held!r}')
    owner = held[0].get('owner')
    if owner != 'sub-root':
        raise BenchFailure(
            f'{host}/subagent parity: lineage mismatch, expected handoff owner="sub-root", got owner={owner!r}'
        )
    return {'ok': True, 'handoff_owner': owner, 'verified_via': 'agent_status_held_owner'}


def run_subagent_phase(
    root, spec, bins, env, count_bins, shim_err, strace_bin, strace_err,
    trap_bins, sysbin, sysbin_no_git, home, tmp_dir, w, file_path,
    transcript_path, allow_ctx, reps, warmup, git_mode,
    entry_cmd_fn, count_payload_fn, assert_context_fn, stats_fn,
):
    """Run timed subagent hooks, short-circuit trap check, and process counts."""
    host = spec['host']

    def verify_fn(h, k, res, allow_context=False):
        return verify_subagent_result(h, k, res, allow_context=allow_context, assert_context_fn=assert_context_fn)

    def invoke_sub(kind, agent_id, allow_ctx=False, stop_hook_active=False):
        event, body = build_subagent_payload(kind, w, file_path, transcript_path, agent_id, stop_hook_active)
        cmd = entry_cmd_fn(spec['entry'], bins, host, event, w, spec['program'])
        inp = json.dumps(body)
        t0 = time.perf_counter()
        res = run(cmd, w, env, inp, check=False)
        ms = (time.perf_counter() - t0) * 1000.0
        delivered = verify_fn(host, kind, res, allow_context=allow_ctx)
        return ms, delivered

    # Seed root subagent (depth 1) and cached worker subagent (depth 2) outside timing.
    for seed_id in ('sub-root', 'sub-hot'):
        append_text(file_path, f'seed-{seed_id}\n')
        invoke_sub('sub_post_edit_first', seed_id, allow_ctx=allow_ctx)

    for i in range(warmup):
        wid = f'sub-warm-{i}'
        invoke_sub('sub_pre_tool', wid)
        append_text(file_path, f'sub-warm-first {i}\n')
        invoke_sub('sub_post_edit_first', wid, allow_ctx=allow_ctx)
        append_text(file_path, f'sub-warm-cached {i}\n')
        invoke_sub('sub_post_edit_cached', 'sub-hot', allow_ctx=allow_ctx)
        invoke_sub('sub_stop', wid)

    samples = {k: [] for k in SUBAGENT_METRICS}
    for i in range(reps):
        rid = f'sub-rep-{i}'
        samples['sub_pre_tool'].append(invoke_sub('sub_pre_tool', rid)[0])
        append_text(file_path, f'sub-rep-first {i}\n')
        samples['sub_post_edit_first'].append(invoke_sub('sub_post_edit_first', rid, allow_ctx=allow_ctx)[0])
        append_text(file_path, f'sub-rep-cached {i}\n')
        samples['sub_post_edit_cached'].append(invoke_sub('sub_post_edit_cached', 'sub-hot', allow_ctx=allow_ctx)[0])
        samples['sub_stop'].append(invoke_sub('sub_stop', rid)[0])

    # Independent short-circuit trap check for subagent ordinary PreToolUse.
    sc_ev, sc_body = build_subagent_payload('sub_pre_tool', w, file_path, transcript_path, 'sub-trap')
    sc_cmd = entry_cmd_fn(spec['entry'], bins, host, sc_ev, w, spec['program'])
    sc = verify_short_circuit_cmd(
        root, host, 'sub_pre_tool', sc_cmd, sc_body,
        trap_bins, sysbin_no_git, home, tmp_dir, w, git_mode, verify_fn,
    )

    # Independent process counts for all 4 subagent metrics.
    def cnt(kind, agent_id, allow_c):
        ev, body = build_subagent_payload(kind, w, file_path, transcript_path, agent_id)
        return count_payload_fn(
            spec, bins, count_bins, shim_err, strace_bin, strace_err,
            sysbin, home, tmp_dir, kind, ev, body, w, allow_c, git_mode, verify_fn,
        )

    p_pre = cnt('sub_pre_tool', 'sub-count-pre', False)
    append_text(file_path, 'sub-count-first\n')
    p_first = cnt('sub_post_edit_first', 'sub-count-first', allow_ctx)
    append_text(file_path, 'sub-count-cached\n')
    p_cached = cnt('sub_post_edit_cached', 'sub-hot', allow_ctx)
    p_stop = cnt('sub_stop', 'sub-count-first', False)

    assert_short_circuit_procs(host, 'sub_pre_tool', p_pre)
    for k, p in (('sub_post_edit_first', p_first), ('sub_post_edit_cached', p_cached), ('sub_stop', p_stop)):
        assert_non_short_circuit_procs(host, k, p)
    if host == 'claude-code' and p_first.get('available') and p_cached.get('available') and p_first['git'] <= p_cached['git']:
        raise BenchFailure(
            f'{host}/sub_post_edit_first: lineage lookup appears skipped '
            f'(first git={p_first["git"]} <= cached git={p_cached["git"]})'
        )

    metrics = {
        'sub_pre_tool': stats_fn(samples['sub_pre_tool'], p_pre, short_circuit_check=sc),
        'sub_post_edit_first': stats_fn(samples['sub_post_edit_first'], p_first),
        'sub_post_edit_cached': stats_fn(samples['sub_post_edit_cached'], p_cached),
        'sub_stop': stats_fn(samples['sub_stop'], p_stop),
    }
    return metrics, samples, invoke_sub
