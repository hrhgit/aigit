"""Measure single push rounds against a disposable Git remote. PATH selects the binaries."""
from datetime import datetime
from functools import partial
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic, sleep, time
import json
import os
import subprocess

from multi_daemon import Center, setup
from multi_subscription import BRANCH, check, git_starts


def refs(repo):
    lines = repo.git('for-each-ref', '--format=%(refname) %(objectname)').splitlines()
    return dict(line.split() for line in lines)


def advance(m, name):
    (m.path / name).write_text(name + '\n')
    m.call('git', 'add', name)
    m.call('git', 'commit', '-qm', name)
    tip = m.call('git', 'rev-parse', 'HEAD')
    m.request(dict(op='advance', commit=tip))
    return tip


def push_times(trace, start):
    """Git trace timestamps at the local completion of each push, in order."""
    pushes = set()
    times = []
    for line in trace.read_text().splitlines():
        event = json.loads(line)
        if event['event'] == 'cmd_name' and event['name'] == 'push':
            pushes.add(event['sid'])
        if event['event'] == 'exit' and event['sid'] in pushes:
            end = datetime.fromisoformat(event['time'].replace('Z', '+00:00')).timestamp()
            times.append(round((end - start) * 1000, 1))
    return times


def send_round(root, remote, a, b, label, target=None, *, failure=False, fault='', pause='', action=None):
    sheet = 'refs/aigit/machines/' + a.identity
    copy = 'refs/aigit/remote/origin/machines/' + a.identity
    cmd = ['aigit-multi', 'run', '--once', '--json']
    trace = root / (label + '.trace')
    env = dict(a.env, GIT_TRACE2_EVENT=str(trace), AIGIT_TEST_ERRORPOINT=fault)
    barrier = root / label
    if pause:
        barrier.mkdir()
        env['AIGIT_TEST_PAUSE'] = f'{pause}={barrier}'
    old = refs(remote)[sheet]
    wall = time()
    start = monotonic()
    with subprocess.Popen(cmd, cwd=a.path, env=env, stdout=subprocess.PIPE, text=True) as proc:
        if pause:
            while not (barrier / 'reached').exists():
                if proc.poll() is not None:
                    raise RuntimeError(proc.stdout.read())
                sleep(.005)
            try:
                action()
            finally:
                (barrier / 'go').touch()
        raw = proc.communicate()[0]
    elapsed = round((monotonic() - start) * 1000, 1)
    result = json.loads(raw)
    check((proc.returncode != 0, result['ok']), (failure, not failure))
    current = refs(remote)
    if failure:
        check(result['error'], 'offline' if fault else 'refs_refused')
        check(current[sheet] == old, fault != 'push:2=lost_reply')
        check(a.call('git', 'rev-parse', copy), old)
    else:
        for name in [copy, sheet, 'refs/aigit/remote/origin/seen/machines/' + a.identity]:
            check(a.call('git', 'rev-parse', name), current[sheet])
    peer_ms = None
    if target:
        check(current[version(target)], target['commit'])
        check(remote.git('show', target['commit'] + ':message'), target['body'])
        check(json.loads(b.call(*cmd))['ok'], True)
        peer_ms = b.visible(dict(target, start=start))
        if peer_ms is None:
            raise ValueError('missing draft ' + label)
        if result['pushed_main']:
            check(b.request(dict(op='main'))['main'], current[BRANCH])
            peer_ms = (monotonic() - start) * 1000
        peer_ms = round(peer_ms, 1)
    git = git_starts(trace)
    stages = push_times(trace, wall)
    check(len(stages), git['push'])
    print(json.dumps(dict(label=label, git=sum(git.values()), commands=git, stages_ms=stages,
                          ms=elapsed, visible_ms=peer_ms, error=result.get('error'))), flush=True)
    return result


def version(target):
    return 'refs/aigit/v/' + target['id'] + '/' + target['commit']


def interval(root):
    remote, _ = setup(root)
    sender = Center(root, remote, 'active')
    peer = Center(root, remote, 'observer')
    once = ['aigit-multi', 'run', '--once', '--json']
    for m in (sender, peer, sender):
        check(json.loads(m.call(*once))['ok'], True)
    state = sender.path / '.git/aigit/multi/state.json'
    stamps = []
    sender.start()
    try:
        sender.settle()
        for n in range(3):
            target = sender.publish(n)
            while version(target) not in refs(remote):
                check(sender.child.poll(), None)
                sleep(.05)
            sender.settle()
            stamps.append(json.loads(state.read_text())['last_push_attempt_at'])
        check(json.loads(peer.call(*once))['ok'], True)
        check(peer.visible(target) is not None, True)
    finally:
        sender.stop()
    gaps = [b - a for a, b in zip(stamps, stamps[1:])]
    check(min(gaps) >= 2, True)
    starts = []
    for line in sender.trace.read_text().splitlines():
        event = json.loads(line)
        if event['event'] == 'start' and 'push' in event['argv'] and any(
                ':refs/aigit/v/' in arg and not arg.startswith(':') for arg in event['argv']):
            starts.append(datetime.fromisoformat(event['time'].replace('Z', '+00:00')))
    check(len(starts), 3)
    actual = [round((b - a).total_seconds() * 1000, 1) for a, b in zip(starts, starts[1:])]
    print(json.dumps(dict(label='interval', attempt_s=gaps, starts_ms=actual)), flush=True)


def run(root):
    remote, _ = setup(root)
    remote.git('config', 'receive.advertiseAtomic', 'false')
    a = Center(root, remote, 'sender')
    b = Center(root, remote, 'peer')
    sheet = 'refs/aigit/machines/' + a.identity
    cmd = ['aigit-multi', 'run', '--once', '--json']
    for m in (a, b):
        m.call('git', 'config', '--unset-all', 'aigit.onEvent')
    for m in (a, b, a, b):
        check(json.loads(m.call(*cmd))['ok'], True)
    hook = remote.path / 'hooks' / 'update'

    def reject(pattern):
        hook.write_text('#!/bin/sh\ncase "$1" in ' + pattern + ') exit 1;; esac\nexit 0\n')
        hook.chmod(0o755)

    send = partial(send_round, root, remote, a, b)
    send('idle')
    burst = [a.publish(i) for i in range(4)]
    first = burst[-1]
    check(send('burst', first)['pushed_versions'], 1)
    check([r for r in refs(remote) if r.startswith('refs/aigit/v/')], [version(first)])
    second = a.publish(4)
    tip = advance(a, 'main-change')
    check(send('mixed', second)['pushed_main'], True)
    check(refs(remote)[BRANCH], tip)
    check(version(first) in refs(remote), False)

    third = a.publish(5)
    reject('refs/aigit/machines/*')
    send('reject-sheet', failure=True)
    check(refs(remote)[version(second)], second['commit'])
    check(b.visible(second) is not None, True)
    check(refs(remote)[version(third)], third['commit'])
    hook.unlink()
    send('retry-sheet', third)
    check(version(second) in refs(remote), False)

    fourth = a.publish(6)
    send('disconnect', failure=True, fault='push:2=lost_reply')
    check(refs(remote)[version(third)], third['commit'])
    check(refs(remote)[sheet], a.call('git', 'rev-parse', sheet))
    check(send('recover', fourth)['pushed_manifest'], False)
    fifth = a.publish(7)
    previous = refs(remote)[sheet]

    def delayed():
        check(refs(remote)[sheet] == previous, False)
        check(a.call('git', 'rev-parse', 'refs/aigit/remote/origin/machines/' + a.identity), previous)
        check(refs(remote)[version(fourth)], fourth['commit'])
        sleep(.1)

    send('late', fifth, pause='after_push:2', action=delayed)
    check(version(fourth) in refs(remote), False)
    sixth = a.publish(8)
    local = advance(a, 'mine')
    reject('refs/aigit/v/*')
    send('partial', failure=True)
    check(refs(remote)[BRANCH], local)
    check(version(sixth) in refs(remote), False)
    check(refs(remote)[version(fifth)], fifth['commit'])
    check(b.visible(fifth) is not None, True)
    hook.unlink()
    send('retry-partial', sixth)

    seventh = a.publish(9)
    mine = advance(a, 'left')
    other = advance(b, 'right')

    def compete():
        b.call('git', 'push', '-q', 'origin', 'main')
        check(refs(remote)[BRANCH], other)

    race = send('race', seventh, pause='before_push:1', action=compete)
    check(race['pushed_main'], False)
    check(race['trunk_relation'], 'diverged')
    check(refs(remote)[BRANCH], other)
    check(a.request(dict(op='main'))['main'], mine)
    check(send('retry-race', seventh)['merged_main'], True)
    merge = refs(remote)[BRANCH]
    check(remote.git('show', '-s', '--format=%P', merge).split(), [other, mine])

    checked_push(root, remote, a, b, send, merge)


def checked_push(root, remote, a, b, send, merge):
    gate = root / 'aigit-gate'
    gate.write_text('''#!/usr/bin/env python3
import json, sys
req = json.load(sys.stdin)
answer = 'passed' if req['published'] else 'publish'
print(json.dumps(dict(protocol=1, op='check', ok=True, result=dict(commit=req['commit'], decision=answer))))
''')
    gate.chmod(0o755)
    a.env['PATH'] = str(root) + os.pathsep + a.env['PATH']
    a.call('git', 'config', 'aigit-multi.check', 'v1:gate')
    eighth = a.publish(10)
    candidate = advance(a, 'checked')
    check(send('candidate', eighth)['check']['decision'], 'pending')
    check(refs(remote)[BRANCH], merge)
    check(b.request(dict(op='main'))['main'], merge)
    check(refs(remote)['refs/heads/aigit-check/' + a.identity], candidate)
    check(send('approved', eighth)['pushed_main'], True)
    check(refs(remote)[BRANCH], candidate)
    for m in (a, b):
        check(m.request(dict(op='main'))['main'], candidate)
        m.call('git', 'fsck', '--strict', '--no-progress')
    remote.git('fsck', '--strict', '--no-progress')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        run(Path(tmp))
    with TemporaryDirectory() as tmp:
        interval(Path(tmp))
