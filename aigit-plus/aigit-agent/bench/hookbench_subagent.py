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
    write_meta('sub-peer', '', 1)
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


def verify_subagent_result(host, kind, res, allow_context=False, assert_context_fn=None, expect_block=False):
    ctx = f'{host}/{kind}'
    if res.returncode != 0:
        raise BenchFailure(f'{ctx}: exited {res.returncode}; stderr={res.stderr.strip()[:300]!r}')
    if res.stderr.strip():
        raise BenchFailure(f'{ctx}: unexpected stderr: {res.stderr.strip()[:300]!r}')
    out = res.stdout.strip()
    if kind == 'sub_pre_tool':
        if out:
            raise BenchFailure(f'{ctx}: expected empty stdout, got {out[:240]!r}')
        return False
    if kind == 'sub_stop':
        if expect_block:
            if not out:
                raise BenchFailure(f'{ctx}: expected block reply for explicitly addressed todo, got empty stdout')
            obj = parse_json_obj(out, ctx)
            reason = obj.get('reason')
            if obj.get('decision') != 'block' or not isinstance(reason, str) or not reason.strip():
                raise BenchFailure(f'{ctx}: expected block decision with non-empty reason, got {obj!r}')
            return reason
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


def _read_subagent_status(aigit_bin, w, env, host):
    res = run([aigit_bin, '-C', w, 'agent', 'status', '--json'], w, env)
    st = parse_json_obj(res.stdout, f'{host}/subagent status')
    if st.get('ok') is not True:
        raise BenchFailure(f'{host}/subagent parity: agent status returned ok={st.get("ok")!r}')
    w_real = os.path.realpath(w)
    entry = next((d for d in st.get('dirs', []) if isinstance(d, dict) and os.path.realpath(d.get('dir', '')) == w_real), None)
    if entry is None:
        raise BenchFailure(f'{host}/subagent parity: workdir missing from status')
    if entry.get('unconfirmed') is not None or entry.get('rejected') is not None:
        raise BenchFailure(
            f'{host}/subagent parity: unexpected unconfirmed={entry.get("unconfirmed")!r} '
            f'rejected={entry.get("rejected")!r}'
        )
    if entry.get('alarms'):
        raise BenchFailure(f'{host}/subagent parity: unexpected alarms={entry.get("alarms")!r}')
    held_by_key = {}
    for item in entry.get('held') or []:
        if isinstance(item, dict) and isinstance(item.get('key'), str):
            if item['key'] in held_by_key:
                raise BenchFailure(f'{host}/subagent parity: duplicate held key {item["key"]!r}')
            held_by_key[item['key']] = item
    return held_by_key


def _read_session_agents(w, env, host):
    common = run(
        ['git', '-C', w, 'rev-parse', '--path-format=absolute', '--git-common-dir'],
        w, env,
    ).stdout.strip()
    dirs_path = os.path.join(common, 'aigit', 'agent', 'dirs')
    w_real = os.path.realpath(w)
    if os.path.isdir(dirs_path):
        for name in os.listdir(dirs_path):
            if not name.endswith('.json') or name.endswith('.seen.json'):
                continue
            with open(os.path.join(dirs_path, name), encoding='utf-8') as fh:
                data = json.load(fh)
            if isinstance(data, dict) and os.path.realpath(data.get('dir', '')) == w_real:
                agents = (data.get('session') or {}).get('agents')
                return agents if isinstance(agents, dict) else {}
    raise BenchFailure(f'{host}/subagent parity: state file missing under {dirs_path}')


def _assert_lineage_entry(agents, host, agent_id, expected_parent):
    entry = agents.get(agent_id)
    if not isinstance(entry, dict):
        raise BenchFailure(f'{host}/subagent parity ({agent_id}): lineage mismatch, missing from session.agents')
    parent = entry.get('parent')
    unknown = bool(entry.get('lineage_unknown', False))
    if parent != expected_parent or unknown:
        raise BenchFailure(
            f'{host}/subagent parity ({agent_id}): lineage mismatch, '
            f'expected parent={expected_parent!r} unknown=False, got parent={parent!r} unknown={unknown!r}'
        )


def _assert_explicit_to(held_by_key, host, agent_id, key, label):
    item = held_by_key.get(key)
    if item is None or item.get('todo') is not True:
        raise BenchFailure(f'{host}/subagent parity ({agent_id}): expected todo {key!r} ({label}), got {item!r}')
    if item.get('sent') is not False:
        raise BenchFailure(f'{host}/subagent parity ({agent_id}): todo {key!r} unexpectedly sent ({label}): {item!r}')
    expected_to = {'mode': 'ids', 'ids': [agent_id]}
    if item.get('to') != expected_to:
        raise BenchFailure(
            f'{host}/subagent parity ({agent_id}): {label} expected to={expected_to!r}, got to={item.get("to")!r}'
        )
    if 'owner' in item:
        raise BenchFailure(f'{host}/subagent parity ({agent_id}): unexpected legacy owner field: {item!r}')


def _verify_retained_to(
    aigit_bin, w, env, host, file_path, invoke_sub,
    agent_id, key, text, expected_parent, *, edit_kind,
):
    append_text(file_path, f'{key}-edit\n')
    invoke_sub(edit_kind, agent_id, allow_ctx=True)
    _assert_lineage_entry(_read_session_agents(w, env, host), host, agent_id, expected_parent)
    run(
        [aigit_bin, '-C', w, 'agent', 'tell', '--key', key,
         '--to', agent_id, '--todo', '--path', 'src/m0.txt', '--text', text],
        w, env,
    )
    invoke_sub('sub_stop', agent_id, allow_ctx=False, stop_hook_active=True)
    _assert_explicit_to(_read_subagent_status(aigit_bin, w, env, host), host, agent_id, key, 'after stop')


def verify_subagent_lineage_parity(bins, env, host, w, file_path, invoke_sub, reps):
    """Verify real `session.agents` lineage facts and explicit `--to` retention identically."""
    aigit_bin = os.path.join(bins, exe_name('aigit'))
    child_checks = [
        # Reuses cached parent recorded during counted `sub_post_edit_first` without re-querying.
        ('sub-count-first', 'bench-sub-first-handoff', 'first subagent lineage check', 'sub_post_edit_cached'),
        (f'sub-rep-{reps - 1}', 'bench-sub-rep-handoff', 'timed subagent lineage check', 'sub_post_edit_cached'),
        ('sub-handoff', 'bench-sub-handoff', 'lineage parity check', 'sub_post_edit_first'),
    ]

    for agent_id, key, text, edit_kind in child_checks:
        _verify_retained_to(
            aigit_bin, w, env, host, file_path, invoke_sub,
            agent_id, key, text, 'sub-root', edit_kind=edit_kind,
        )

    # Depth-1 peer (`parentAgentId=""`, `spawnDepth=1`) must record parent="" (catches hardcoded non-root parent).
    _verify_retained_to(
        aigit_bin, w, env, host, file_path, invoke_sub,
        'sub-peer', 'bench-sub-peer-handoff', 'root peer lineage check', '', edit_kind='sub_post_edit_first',
    )

    all_checks = [*child_checks, ('sub-peer', 'bench-sub-peer-handoff', 'root peer lineage check', 'sub_post_edit_first')]

    # Neither sibling (`sub-hot`) nor parent (`sub-root`) may receive any child's explicit `--to` todo.
    invoke_sub('sub_stop', 'sub-hot', allow_ctx=False, stop_hook_active=False)
    invoke_sub('sub_stop', 'sub-root', allow_ctx=False, stop_hook_active=False)
    held_after_others = _read_subagent_status(aigit_bin, w, env, host)
    for agent_id, key, _, _ in all_checks:
        _assert_explicit_to(held_after_others, host, agent_id, key, 'after sibling and parent stop')

    # Each original explicit address still receives only its own todo once and settles it.
    for agent_id, key, text, _ in all_checks:
        _, reason = invoke_sub('sub_stop', agent_id, allow_ctx=False, stop_hook_active=False, expect_block=True)
        if text not in reason:
            raise BenchFailure(
                f'{host}/subagent parity ({agent_id}): SubagentStop reply missing {text!r}: {reason[:240]!r}'
            )
        for other_id, _, other_text, _ in all_checks:
            if other_id != agent_id and other_text in reason:
                raise BenchFailure(
                    f'{host}/subagent parity ({agent_id}): received foreign todo {other_text!r}: {reason[:240]!r}'
                )
        held_after = _read_subagent_status(aigit_bin, w, env, host)
        if key in held_after:
            raise BenchFailure(
                f'{host}/subagent parity ({agent_id}): todo {key!r} still held after own reply: {held_after[key]!r}'
            )

    return {
        'ok': True,
        'parents': {
            **{agent_id: 'sub-root' for agent_id, _, _, _ in child_checks},
            'sub-peer': '',
        },
        'checked_agents': [agent_id for agent_id, _, _, _ in child_checks],
        'retained_explicit_to': True,
        'parent_did_not_receive_child_todo': True,
        'verified_via': 'session_agents_lineage_and_explicit_to_status_and_stop_reply',
    }


def run_subagent_phase(
    root, spec, bins, env, count_bins, shim_err, strace_bin, strace_err,
    trap_bins, sysbin, sysbin_no_git, home, tmp_dir, w, file_path,
    transcript_path, allow_ctx, reps, warmup, git_mode,
    entry_cmd_fn, count_payload_fn, assert_context_fn, stats_fn,
):
    """Run timed subagent hooks, short-circuit trap check, and process counts."""
    host = spec['host']

    def verify_fn(h, k, res, allow_context=False, expect_block=False):
        return verify_subagent_result(
            h, k, res,
            allow_context=allow_context,
            assert_context_fn=assert_context_fn,
            expect_block=expect_block,
        )

    def invoke_sub(kind, agent_id, allow_ctx=False, stop_hook_active=False, expect_block=False):
        event, body = build_subagent_payload(kind, w, file_path, transcript_path, agent_id, stop_hook_active)
        cmd = entry_cmd_fn(spec['entry'], bins, host, event, w, spec['program'])
        inp = json.dumps(body)
        t0 = time.perf_counter()
        res = run(cmd, w, env, inp, check=False)
        ms = (time.perf_counter() - t0) * 1000.0
        result = verify_fn(host, kind, res, allow_context=allow_ctx, expect_block=expect_block)
        return ms, result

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

    metrics = {
        'sub_pre_tool': stats_fn(samples['sub_pre_tool'], p_pre, short_circuit_check=sc),
        'sub_post_edit_first': stats_fn(samples['sub_post_edit_first'], p_first),
        'sub_post_edit_cached': stats_fn(samples['sub_post_edit_cached'], p_cached),
        'sub_stop': stats_fn(samples['sub_stop'], p_stop),
    }
    return metrics, samples, invoke_sub
