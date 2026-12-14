#!/usr/bin/env python3
"""Feed recorded Codex hook payloads to `aigit-agent-codex` and show its holds.

Takes the sanitized JSONL written by `codex_bg_probe.py`, builds a
temporary repository with an aigit center and one connected work directory,
sends each recorded hook of one scenario, in recorded order, to
`aigit-agent-codex hook <event>` from the given build, and after every hook
prints the agent's open holds (from its state file) and the kernel's
`aigit hold --list`. Nothing outside the temporary directory is touched;
no host, model or network is involved. Background landings are disabled
(`AIGIT_NO_RUNNER=1`) so only the hold bookkeeping is observed.

usage:
  codex_bg_replay.py <bin_dir> <sample.jsonl> --scenario NAME [--keep]
"""
import argparse
import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile

from hookbench_procs import exe_name, validate_bin_dir, validate_executable


def make_env(bin_dir, home):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('AIGIT_', 'GIT_', 'CODEX_'))}
    env.update(PATH=bin_dir + os.pathsep + env.get('PATH', ''), HOME=home,
               XDG_CONFIG_HOME=os.path.join(home, '.config'),
               GIT_CONFIG_GLOBAL=os.path.join(home, '.gitconfig'),
               GIT_CONFIG_NOSYSTEM='1', AIGIT_NO_RUNNER='1')
    return env


def run(args, cwd, env, inp=None):
    return subprocess.run(args, cwd=cwd, env=env, input=inp, capture_output=True,
                          text=True, check=True)


def make_scene(root, bin_dir, env, adapter):
    repo, work = os.path.join(root, 'repo'), os.path.join(root, 'w')
    os.makedirs(repo)
    for args in (['init', '-q', '-b', 'main'], ['config', 'user.name', 'probe'],
                 ['config', 'user.email', 'probe@invalid']):
        run(['git', *args], repo, env)
    with open(os.path.join(repo, 'f.txt'), 'w') as f:
        f.write('one\n')
    run(['git', 'add', '.'], repo, env)
    run(['git', 'commit', '-qm', 'init'], repo, env)
    aigit = os.path.join(bin_dir, exe_name('aigit'))
    run([aigit, 'init', '--json'], repo, env)
    run(['git', 'config', '--local', 'aigit-agent.host.codex.path', adapter], repo, env)
    run([aigit, 'connect', '../w', '--json'], repo, env)
    return repo, work


def agent_holds(repo):
    """`(agent, kind, tool_id)` for every hold in the agent's state files."""
    out = []
    pattern = os.path.join(repo, '.git', 'aigit', 'agent', 'dirs', '*.json')
    for path in sorted(glob.glob(pattern)):
        with open(path) as f:
            state = json.load(f)
        for h in (state.get('session') or {}).get('holds') or []:
            kind = h.get('kind') or {}
            ids = kind.get('tool_id') or sorted((kind.get('sources') or {}).keys())
            out.append([h.get('agent', ''), kind.get('kind'), ids])
    return out


def kernel_holds(work, bin_dir, env):
    res = run([os.path.join(bin_dir, exe_name('aigit')), 'hold', '--list', '--json'], work, env)
    return len(json.loads(res.stdout).get('holds') or [])


def load(sample, scenario):
    with open(sample, encoding='utf-8') as f:
        rows = [json.loads(line) for line in f if line.strip()]
    return [r for r in rows if r.get('kind') == 'hook' and r.get('scenario') == scenario]


def replay(opts):
    bin_dir = validate_bin_dir(opts.bin_dir, 'bin_dir')
    adapter = validate_executable(os.path.join(bin_dir, exe_name('aigit-agent-codex')), 'Codex adapter')
    hooks = load(opts.sample, opts.scenario)
    if not hooks:
        sys.exit('no hooks for scenario %s in %s' % (opts.scenario, opts.sample))
    root = tempfile.mkdtemp(prefix='codex-bg-replay-')
    try:
        os.makedirs(os.path.join(root, 'home'))
        env = make_env(bin_dir, os.path.join(root, 'home'))
        repo, work = make_scene(root, bin_dir, env, adapter)
        for row in hooks:
            payload = {k: v for k, v in row.items() if k not in ('kind', 'scenario', 'at_s')}
            payload['cwd'] = work
            payload['transcript_path'] = os.devnull
            event = payload['hook_event_name']
            res = subprocess.run([adapter, 'hook', event], cwd=work, env=env,
                                 input=json.dumps(payload), capture_output=True, text=True)
            print(json.dumps({
                'at_s': row.get('at_s'), 'event': event, 'turn': payload.get('turn_id'),
                'tool_use_id': payload.get('tool_use_id'), 'exit': res.returncode,
                'reply': res.stdout.strip() or None, 'agent_holds': agent_holds(repo),
                'kernel_holds': kernel_holds(work, bin_dir, env)}, ensure_ascii=False))
    finally:
        if opts.keep:
            print('kept', root, file=sys.stderr)
        else:
            shutil.rmtree(root, ignore_errors=True)
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('bin_dir')
    ap.add_argument('sample')
    ap.add_argument('--scenario', required=True)
    ap.add_argument('--keep', action='store_true')
    return replay(ap.parse_args(argv))


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
