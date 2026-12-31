"""Run from the disposable src checkout after warm_cost_check.py (see warm-cost.md)."""

import fcntl
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile

from warm_cost_check import digest, go, run


def observe(folder):
    # Count tool invocations independently of Cargo replaying previous output.
    for name in ('go', 'rustc'):
        os.environ['TRIAL_' + name.upper()] = shutil.which(name)
        wrapper = folder / name
        wrapper.write_text('''#!/bin/sh
case "${0##*/}" in
    go) tool=$TRIAL_GO ;;
    rustc) tool=$TRIAL_RUSTC ;;
esac
printf '%s\\n' "$1" >> "$0.calls"
if [ "$1" = build ] && [ -f "$0.fail" ]; then
    mv "$0.fail" "$0.failed" && exit 27
fi
"$tool" "$@"
status=$?
if [ "$2" = -debug-actiongraph ] && [ -f "$3" ]; then
    cp "$3" "$0-$$.json"
fi
exit $status
''')
        wrapper.chmod(0o755)
    os.environ['PATH'] = str(folder) + os.pathsep + os.environ['PATH']


def rust(folder, cache):
    source = folder / 'input.rs'
    original = '#[test] fn value() { assert_eq!(1, 1); }\n'
    source.write_text(original)
    command = ['.aigit/warm-rustc', 'rustc', '--crate-name', 'probe', '--test',
               '--emit=dep-info,link', '-C', 'extra-filename=-turn', '--out-dir', folder, source]
    # Enter directly so Cargo's target lock cannot hide duplicate builds.
    children = [subprocess.Popen(command) for _ in range(4)]
    if [p.wait() for p in children] != [0] * 4:
        raise AssertionError('concurrent compilation failed')
    calls = (folder / 'rustc.calls').read_text().splitlines()
    if calls.count('--crate-name') != 1:
        raise AssertionError(calls)
    program = folder / 'probe-turn'
    subprocess.run([program], check=True)
    reference = digest(program)
    before = source.stat()
    source.write_text(original.replace('1, 1', '1, 2'))
    os.utime(source, ns=(before.st_atime_ns, before.st_mtime_ns))
    subprocess.run(command, check=True)
    if subprocess.run([program]).returncode != 101:
        raise AssertionError('missed equal-size edit')
    source.write_text(original)
    subprocess.run(command, check=True)
    if digest(program) != reference:
        raise AssertionError('restore differs')
    entry = next(p for p in (cache / 'rust').glob('*/*/program') if digest(p) == reference)
    entry.write_bytes(b'corrupt')
    subprocess.run(command, check=True)
    subprocess.run([program], check=True)
    if digest(program) != reference:
        raise AssertionError('rebuild differs')


def golang(root, folder, cache):
    version = folder.name
    commands = [(root / ws, go(folder / f'output-{i}', version))
                for i, ws in enumerate(('src', 'other') * 2)]
    run(root, 'concurrent', commands)
    calls = (folder / 'go.calls').read_text().splitlines()
    links = sum(1 for graph in folder.glob('go-*.json')
                for a in json.loads(graph.read_bytes()) if a['Mode'] == 'link' and a['Cmd'])
    if calls.count('build') != 1 or calls.count('list') != 3 or links != 1:
        raise AssertionError((calls, links))
    native = go(folder / 'native', version)
    subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false', *native[2:]],
                   check=True)
    reference = digest(native[-2])
    if {digest(args[-2]) for _, args in commands} != {reference}:
        raise AssertionError('different Go executables')
    entry = next(p for p in (cache / 'go').glob('*/program') if digest(p) == reference)
    entry.write_bytes(b'corrupt')
    output = commands[0][1][-2]
    output.unlink()
    run(root, 'corrupt', commands[:1])
    if digest(output) != reference:
        raise AssertionError('corrupt executable returned')
    (folder / 'go.fail').touch()
    retry = [(root / 'other', go(folder / 'retry', version + 'retry'))]
    run(root, 'first failure', retry, 27)
    run(root, 'retry', retry)


def wait_for_owner(root, folder, cache, warm):
    # Simulate an owner that exits before publishing. Send the waiting task
    # through the same request identity as a real first build.
    version = folder.name + 'change'
    command = go(folder / 'waiter', version)
    identity = cache / 'go/requests' / warm['key'](command[2:4] + command[6:])
    other = root / 'other'
    source = other / 'aigit-plus/aigit-logs/main.go'
    original = source.read_bytes()
    changed = original.replace(b'kit.Start("aigit-logs"', b'kit.Start("aigit-LOgs"')
    if changed == original:
        raise ValueError('missing edit site')
    try:
        with warm['turn'](identity):
            # Same name in another language must be free while this one is held.
            with (cache / 'rust' / identity.with_suffix('.lock').name).open('ab') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            child = subprocess.Popen(['sh', '.aigit/warm', *command], cwd=other)
            native = go(folder / 'original', version)
            subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                            *native[2:]], cwd=root / 'src', check=True)
            source.write_bytes(changed)
        if child.wait():
            raise AssertionError('waiting build failed')
        direct = go(folder / 'changed', version)
        subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                        *direct[2:]], cwd=other, check=True)
        if digest(command[-2]) != digest(direct[-2]) or digest(native[-2]) == digest(direct[-2]):
            raise AssertionError('wrong worktree after waiting')
        previous = go(folder / 'previous', version)
        run(root, 'original tree', [(root / 'src', previous)])
        if digest(previous[-2]) != digest(native[-2]):
            raise AssertionError('original tree differs')
    finally:
        source.write_bytes(original)


if __name__ == '__main__':
    src = Path.cwd()
    volume = src.parent
    warm = runpy.run_path('.aigit/warm.py')
    store = warm['cache_root']('rust').parent
    if not volume.is_mount() or not store.resolve().is_relative_to(volume):
        raise ValueError('expected a Git checkout in a disposable image')
    with tempfile.TemporaryDirectory(dir=volume) as name:
        scratch = Path(name)
        observe(scratch)
        rust(scratch, store)
        golang(volume, scratch, store)
        wait_for_owner(volume, scratch, store, warm)
