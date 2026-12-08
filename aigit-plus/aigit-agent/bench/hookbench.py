#!/usr/bin/env python3
"""Time aigit-agent hooks per tool call (Claude payloads).

usage: hookbench.py <bin_dir> <out.json> [--files N,...] [--words N,...] [--reps N]
"""
import json, os, shutil, statistics, subprocess, sys, tempfile, time, argparse

ap = argparse.ArgumentParser()
ap.add_argument('bin_dir'); ap.add_argument('out')
ap.add_argument('--files', default='10,2000'); ap.add_argument('--words', default='0,200')
ap.add_argument('--reps', type=int, default=30)
a = ap.parse_args()

src = os.path.abspath(a.bin_dir)
root = tempfile.mkdtemp(prefix='hookbench-')
bins = os.path.join(root, 'bin'); os.makedirs(bins)
for n in ['aigit', 'aigit-agent']:
    shutil.copy2(os.path.join(src, n), bins)
home = os.path.join(root, 'home'); os.makedirs(home)
env = dict(os.environ, PATH=bins + ':' + os.environ['PATH'], HOME=home,
           XDG_CONFIG_HOME=os.path.join(home, '.config'), GIT_CONFIG_NOSYSTEM='1')

def run(args, cwd, inp=None):
    return subprocess.run(args, cwd=cwd, env=env, input=inp, capture_output=True, text=True, check=True)

def hook(name, payload, cwd):
    t = time.perf_counter()
    run(['aigit-agent', 'hook', 'claude', name], cwd, json.dumps(payload))
    return (time.perf_counter() - t) * 1000

def scene(nfiles, nwords):
    base = tempfile.mkdtemp(dir=root)
    repo = os.path.join(base, 'repo'); os.makedirs(os.path.join(repo, 'src'))
    run(['git', 'init', '-q', '-b', 'main'], repo)
    run(['git', 'config', 'user.name', 't'], repo); run(['git', 'config', 'user.email', 't@e'], repo)
    for i in range(nfiles):
        with open(os.path.join(repo, 'src', f'm{i}.txt'), 'w') as f: f.write(f'line {i}\n' * 20)
    run(['git', 'add', '.'], repo); run(['git', 'commit', '-qm', 'init'], repo)
    run(['aigit', 'init'], repo); run(['aigit', 'connect', '../w'], repo)
    w = os.path.join(base, 'w')
    for i in range(nwords):
        run(['aigit', '-C', w, 'agent', 'tell', '--key', f'k{i}', '--path', f'src/m{(i+1) % nfiles}.txt',
             '--text', f'note {i}'], w)
    return w

def payload(w, event, tool=None, inp=None):
    p = {'session_id': 's1', 'transcript_path': '/dev/null', 'cwd': w, 'hook_event_name': event}
    if tool:
        p['tool_name'] = tool; p['tool_input'] = inp; p['tool_response'] = {'success': True}
    return p

def stats(xs):
    xs = sorted(xs)
    return {'median_ms': round(statistics.median(xs), 1), 'p90_ms': round(xs[int(len(xs) * 0.9) - 1], 1),
            'max_ms': round(xs[-1], 1)}

res = []
for nf in [int(x) for x in a.files.split(',')]:
    for nw in [int(x) for x in a.words.split(',')]:
        w = scene(nf, nw)
        hook('SessionStart', payload(w, 'SessionStart'), w)
        row = {'files': nf, 'words': nw}
        pre, post_e, post_r = [], [], []
        for i in range(a.reps):
            f = os.path.join(w, 'src', 'm0.txt')
            pre.append(hook('PreToolUse', payload(w, 'PreToolUse', 'Edit', {'file_path': f}), w))
            with open(f, 'a') as fh: fh.write(f'edit {i}\n')
            post_e.append(hook('PostToolUse', payload(w, 'PostToolUse', 'Edit', {'file_path': f}), w))
            post_r.append(hook('PostToolUse', payload(w, 'PostToolUse', 'Read', {'file_path': f}), w))
        row['pre_tool'] = stats(pre); row['post_edit'] = stats(post_e); row['post_read'] = stats(post_r)
        print(json.dumps(row), flush=True)
        res.append(row)
json.dump({'bin_dir': src, 'reps': a.reps, 'rows': res}, open(a.out, 'w'), indent=1)
shutil.rmtree(root, ignore_errors=True)
