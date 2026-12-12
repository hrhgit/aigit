#!/usr/bin/env python3
"""Time aigit-agent hooks per tool call across hosts/entries with P95 and process counts.

usage:
  hookbench.py <bin_dir> <out.json> [--host claude|codex|agy|dsh]
               [--entry CMD_TEMPLATE] [--compare-bin-dir DIR] [--compare-entry CMD_TEMPLATE]
               [--files N,...] [--words N,...] [--reps N] [--warmup N]
"""
import argparse
import json
import math
import os
import shlex
import shutil
import statistics
import subprocess
import tempfile
import time

DEFAULT_ENTRY = '{bin_dir}/aigit-agent hook {host} {event}'
HOST_SPECS = {
    'claude': {
        'session_start': 'SessionStart',
        'pre_tool': 'PreToolUse',
        'post_edit': 'PostToolUse',
        'post_read': 'PostToolUse',
    },
    'codex': {
        'session_start': 'SessionStart',
        'pre_tool': 'PreToolUse',
        'post_edit': 'PostToolUse',
        'post_read': 'PostToolUse',
    },
    'agy': {
        'session_start': 'SessionStart',
        'pre_tool': 'PreToolUse',
        'post_edit': 'PostToolUse',
        'post_read': 'PostToolUse',
    },
    'dsh': {
        'session_start': 'session-start',
        'pre_tool': 'before-tool',
        'post_edit': 'after-tool',
        'post_read': 'after-tool',
    },
}


def make_env(bin_dir, home):
    env = dict(os.environ)
    for k in ('AIGIT_AGENT', 'AIGIT_AGENT_LOG', 'AIGIT_AGENT_REPLY', 'AIGIT_EXE', 'AIGIT_NO_RUNNER'):
        env.pop(k, None)
    env.update(
        PATH=bin_dir + os.pathsep + env.get('PATH', ''),
        HOME=home,
        XDG_CONFIG_HOME=os.path.join(home, '.config'),
        GIT_CONFIG_GLOBAL=os.path.join(home, '.gitconfig'),
        GIT_CONFIG_NOSYSTEM='1',
    )
    return env


def run(args, cwd, env, inp=None):
    return subprocess.run(args, cwd=cwd, env=env, input=inp, capture_output=True, text=True, check=True)


def build_payload(host, kind, w, file_path):
    if host == 'claude':
        event = HOST_SPECS[host][kind]
        p = {'session_id': 's1', 'transcript_path': '/dev/null', 'cwd': w, 'hook_event_name': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind in ('pre_tool', 'post_edit'):
            p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
        elif kind == 'post_read':
            p.update(tool_name='Read', tool_input={'file_path': file_path}, tool_response={'success': True})
        return event, p
    if host == 'codex':
        event = HOST_SPECS[host][kind]
        p = {'session_id': 's1', 'transcript_path': '/dev/null', 'cwd': w, 'hook_event_name': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind in ('pre_tool', 'post_edit'):
            p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
        elif kind == 'post_read':
            p.update(tool_name='read_file', tool_input={'file_path': file_path}, tool_response={'success': True})
        return event, p
    if host == 'agy':
        event = HOST_SPECS[host][kind]
        p = {'conversationId': 's1', 'rootConversationId': 's1', 'cwd': w, 'hookEventName': event}
        if kind in ('pre_tool', 'post_edit'):
            p['toolCall'] = {'id': 'c1', 'name': 'edit_file', 'args': {'Path': file_path}}
            if kind == 'post_edit':
                p.update(result='ok', error='')
        elif kind == 'post_read':
            p['toolCall'] = {'id': 'c2', 'name': 'read_file', 'args': {'Path': file_path}}
            p.update(result='Showing lines 1-20 of 20\n', error='')
        return event, p
    event = HOST_SPECS[host][kind]
    p = {'session_id': 's1', 'cwd': w, 'hook': event}
    if kind == 'session_start':
        p['source'] = 'startup'
    elif kind in ('pre_tool', 'post_edit'):
        p.update(tool_name='edit', tool_input={'file_path': file_path})
        if kind == 'post_edit':
            p['tool_result'] = {'is_error': False}
    elif kind == 'post_read':
        p.update(tool_name='read', tool_input={'file_path': file_path}, tool_result={'is_error': False})
    return event, p


def entry_cmd(template, bin_dir, host, event, cwd):
    rendered = template.format(bin_dir=bin_dir, host=host, event=event, cwd=cwd)
    return shlex.split(rendered)


def copy_bins(src_dir, dst_dir):
    os.makedirs(dst_dir, exist_ok=True)
    for name in ('aigit', 'aigit-agent'):
        shutil.copy2(os.path.join(src_dir, name), os.path.join(dst_dir, name))


def make_counting_bins(real_bins, count_bins):
    if os.name != 'posix':
        return None
    os.makedirs(count_bins, exist_ok=True)
    real_git = shutil.which('git')
    targets = {
        'aigit': os.path.join(real_bins, 'aigit'),
        'aigit-agent': os.path.join(real_bins, 'aigit-agent'),
    }
    if real_git:
        targets['git'] = real_git
    for name, target in targets.items():
        shim = os.path.join(count_bins, name)
        with open(shim, 'w') as fh:
            fh.write(
                '#!/bin/sh\n'
                f'if [ -n "$HOOKBENCH_PROC_LOG" ]; then printf "%s\\n" "{name}" >> "$HOOKBENCH_PROC_LOG"; fi\n'
                f'exec "{target}" "$@"\n'
            )
        os.chmod(shim, 0o755)
    return count_bins


def scene(root, env, nfiles, nwords):
    base = tempfile.mkdtemp(dir=root)
    repo = os.path.join(base, 'repo')
    os.makedirs(os.path.join(repo, 'src'))
    run(['git', 'init', '-q', '-b', 'main'], repo, env)
    run(['git', 'config', 'user.name', 't'], repo, env)
    run(['git', 'config', 'user.email', 't@e'], repo, env)
    for i in range(nfiles):
        with open(os.path.join(repo, 'src', f'm{i}.txt'), 'w') as fh:
            fh.write(f'line {i}\n' * 20)
    run(['git', 'add', '.'], repo, env)
    run(['git', 'commit', '-qm', 'init'], repo, env)
    run(['aigit', 'init'], repo, env)
    run(['aigit', 'connect', '../w'], repo, env)
    w = os.path.join(base, 'w')
    for i in range(nwords):
        run(
            [
                'aigit', '-C', w, 'agent', 'tell',
                '--key', f'k{i}', '--path', f'src/m{(i + 1) % nfiles}.txt',
                '--text', f'note {i}',
            ],
            w,
            env,
        )
    return w


def percentile(xs, q):
    idx = max(0, min(len(xs) - 1, math.ceil(len(xs) * q) - 1))
    return round(xs[idx], 1)


def stats(xs, procs=None):
    xs = sorted(xs)
    out = {
        'samples': len(xs),
        'median_ms': round(statistics.median(xs), 1),
        'p90_ms': percentile(xs, 0.90),
        'p95_ms': percentile(xs, 0.95),
        'max_ms': round(xs[-1], 1),
    }
    if procs is not None:
        out['procs'] = procs
    return out


def count_hook_procs(template, count_bins, home, host, kind, w, file_path):
    if count_bins is None:
        return None
    log_path = os.path.join(home, f'procs-{kind}.log')
    if os.path.exists(log_path):
        os.remove(log_path)
    cenv = make_env(count_bins, home)
    cenv['HOOKBENCH_PROC_LOG'] = log_path
    cenv['AIGIT_EXE'] = os.path.join(count_bins, 'aigit')
    event, body = build_payload(host, kind, w, file_path)
    cmd = entry_cmd(template, count_bins, host, event, w)
    run(cmd, w, cenv, json.dumps(body))
    counts = {'aigit_agent': 0, 'aigit': 0, 'git': 0}
    if os.path.exists(log_path):
        with open(log_path) as fh:
            for line in fh:
                name = line.strip()
                if name == 'aigit-agent':
                    counts['aigit_agent'] += 1
                elif name in counts:
                    counts[name] += 1
    entry_is_agent = os.path.basename(cmd[0]) == 'aigit-agent'
    counts['extra_base'] = max(0, counts['aigit_agent'] - 1) if entry_is_agent else counts['aigit_agent']
    counts['total'] = counts['aigit_agent'] + counts['aigit'] + counts['git']
    return counts


def run_entry(root, label, src_bin_dir, template, host, files_list, words_list, reps, warmup):
    bins = os.path.join(root, f'bin-{label}')
    home = os.path.join(root, f'home-{label}')
    count_bins_dir = os.path.join(root, f'count-{label}')
    copy_bins(src_bin_dir, bins)
    os.makedirs(home, exist_ok=True)
    count_bins = make_counting_bins(bins, count_bins_dir)
    env = make_env(bins, home)

    def invoke(kind, w, file_path):
        event, body = build_payload(host, kind, w, file_path)
        cmd = entry_cmd(template, bins, host, event, w)
        t0 = time.perf_counter()
        run(cmd, w, env, json.dumps(body))
        return (time.perf_counter() - t0) * 1000.0

    rows = []
    for nf in files_list:
        for nw in words_list:
            w = scene(root, env, nf, nw)
            f = os.path.join(w, 'src', 'm0.txt')
            invoke('session_start', w, f)
            for i in range(warmup):
                invoke('pre_tool', w, f)
                with open(f, 'a') as fh:
                    fh.write(f'warm {i}\n')
                invoke('post_edit', w, f)
                invoke('post_read', w, f)
            pre, post_e, post_r = [], [], []
            for i in range(reps):
                pre.append(invoke('pre_tool', w, f))
                with open(f, 'a') as fh:
                    fh.write(f'edit {i}\n')
                post_e.append(invoke('post_edit', w, f))
                post_r.append(invoke('post_read', w, f))
            p_pre = count_hook_procs(template, count_bins, home, host, 'pre_tool', w, f)
            with open(f, 'a') as fh:
                fh.write('count\n')
            p_edit = count_hook_procs(template, count_bins, home, host, 'post_edit', w, f)
            p_read = count_hook_procs(template, count_bins, home, host, 'post_read', w, f)
            row = {
                'files': nf,
                'words': nw,
                'pre_tool': stats(pre, p_pre),
                'post_edit': stats(post_e, p_edit),
                'post_read': stats(post_r, p_read),
            }
            print(json.dumps({'label': label, **row}), flush=True)
            rows.append(row)
    return rows


def compare_rows(current, baseline):
    diffs = []
    for cur, base in zip(current, baseline):
        entry = {'files': cur['files'], 'words': cur['words']}
        for metric in ('pre_tool', 'post_edit', 'post_read'):
            c, b = cur[metric], base[metric]
            med_d = round(c['median_ms'] - b['median_ms'], 1)
            p95_d = round(c['p95_ms'] - b['p95_ms'], 1)
            entry[metric] = {
                'median_ms_diff': med_d,
                'median_pct': round((med_d / b['median_ms']) * 100.0, 1) if b['median_ms'] else 0.0,
                'p95_ms_diff': p95_d,
                'p95_pct': round((p95_d / b['p95_ms']) * 100.0, 1) if b['p95_ms'] else 0.0,
            }
        diffs.append(entry)
    return diffs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('bin_dir')
    ap.add_argument('out')
    ap.add_argument('--host', choices=sorted(HOST_SPECS.keys()), default='claude')
    ap.add_argument('--entry', default=DEFAULT_ENTRY)
    ap.add_argument('--compare-bin-dir', default=None)
    ap.add_argument('--compare-entry', default=None)
    ap.add_argument('--files', default='10,2000')
    ap.add_argument('--words', default='0,200')
    ap.add_argument('--reps', type=int, default=30)
    ap.add_argument('--warmup', type=int, default=2)
    a = ap.parse_args()

    src = os.path.abspath(a.bin_dir)
    files_list = [int(x) for x in a.files.split(',')]
    words_list = [int(x) for x in a.words.split(',')]
    root = tempfile.mkdtemp(prefix='hookbench-')
    try:
        rows = run_entry(root, 'current', src, a.entry, a.host, files_list, words_list, a.reps, a.warmup)
        report = {
            'bin_dir': src,
            'host': a.host,
            'entry': a.entry,
            'reps': a.reps,
            'warmup': a.warmup,
            'rows': rows,
        }
        if a.compare_bin_dir or a.compare_entry:
            cmp_bin = os.path.abspath(a.compare_bin_dir) if a.compare_bin_dir else src
            cmp_entry = a.compare_entry or DEFAULT_ENTRY
            cmp_rows = run_entry(root, 'baseline', cmp_bin, cmp_entry, a.host, files_list, words_list, a.reps, a.warmup)
            report['compare'] = {
                'bin_dir': cmp_bin,
                'entry': cmp_entry,
                'rows': cmp_rows,
                'delta': compare_rows(rows, cmp_rows),
            }
        with open(a.out, 'w') as fh:
            json.dump(report, fh, indent=1)
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == '__main__':
    main()
