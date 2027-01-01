"""Check repeated Go tests and their actual Rust/Go fixtures on a private volume."""

import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

from warm_concurrent_check import damage, observe_python
from warm_cost_check import digest, install_scripts, run, scripts
from warm_registry_check import observe


KIT = Path('aigit-plus/aigit-go-kit/kittest/kittest.go')
STAMP = 'TestStampFormat'
LOGS = 'TestARepositoryWithoutACenterIsRefused'


def go_test(root, tree, label, test, package, *, broken=False, direct=False):
    args = ['go', 'test', '-count=1', '-v', '-run', '^' + test + '$', './aigit-plus/' + package]
    run(root, label, [(tree, args)], int(broken), driver=not direct)
    output = (root / 'worker-0.log').read_text()
    verdict = 'FAIL' if broken else 'PASS'
    if f'--- {verdict}: {test} ' not in output or '(cached)' in output:
        raise AssertionError(('test did not execute', output[-800:]))
    return output


def check_repair(root, tree, retry):
    link, = retry.read_text().splitlines()
    identifier, = [arg for arg in json.loads(link) if arg.startswith('-buildid=')]
    key = runpy.run_path(str(tree / '.aigit/warm.py'))['key']
    cached = root / 'src/.git/aigit-build-cache/v1/go-link' / key(identifier) / 'program'
    checksum = digest(cached)
    damage(cached)
    retry.write_text('')
    go_test(root, tree, 'repair-' + tree.name, STAMP, 'aigit-go-kit')
    if len(retry.read_text().splitlines()) != 1 or digest(cached) != checksum:
        raise AssertionError('test program was not repaired with one link')


def check_local(root, tree, retry):
    # This file is read *at test time*. Reusing a link must not reuse a
    # result, even if the file size and modification time have not changed.
    sample = tree / 'aigit-plus/aigit-plugin-kit/samples/file-stamp.json'
    original = sample.read_bytes()
    changed = original.replace(b'"b":42', b'"b":43')
    stamp = sample.stat()
    try:
        for n, data in enumerate((original, changed, original)):
            sample.write_bytes(data)
            os.utime(sample, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            retry.write_text('')
            result = go_test(root, tree, 'read-' + tree.name, STAMP, 'aigit-go-kit', broken=n == 1)
            if not n:
                check_repair(root, tree, retry)
            elif retry.stat().st_size or 'aigit warm: Go hit program' not in result:
                raise AssertionError('a file read by a test forced a new link')
    finally:
        sample.write_bytes(original)
    # A normal test (without -trimpath) can observe absolute source positions.
    probe = tree / 'aigit-plus/aigit-go-kit/warm_path_test.go'
    with probe.open('x') as file:
        file.write('''package kit
import ("runtime"; "testing")
func TestLocalPath(t *testing.T) {
    _, source, _, ok := runtime.Caller(0)
    if !ok { t.Fatal("no source") }
    t.Log(source)
}
''')
    try:
        for n in range(2):
            retry.write_text('')
            output = go_test(root, tree, 'path-' + tree.name, 'TestLocalPath', 'aigit-go-kit')
            if str(probe) not in output or bool(retry.stat().st_size) != (n == 0):
                raise AssertionError(('wrong source location or link count', output[-600:]))
    finally:
        probe.unlink()


def unit(root, scratch, rounds):
    links = scratch / 'python3.links'
    # The Cargo preparation above made the native client available. A miss
    # runs the normal Go worker. The Python audit hook counts real links.
    with scripts(root, 'new'):
        for tree in (root / 'src', root / 'other'):
            check_local(root, tree, links)
        tree = root / 'other'
        for n in range(rounds):
            for side in (('direct', 'client') if n % 2 else ('client', 'direct')):
                links.write_text('')
                result = go_test(root, tree, side + '-go-test', STAMP, 'aigit-go-kit', direct=side == 'direct')
                if links.stat().st_size or ('aigit warm: Go hit program' in result) != (side == 'client'):
                    raise AssertionError('unexpected link')


def fixture(root, scratch, calls, rounds):
    paths = [root / tree / KIT for tree in ('src', 'other')]
    new = paths[0].read_bytes()
    old = subprocess.check_output(['git', 'show', 'HEAD:' + str(KIT)], cwd=root / 'src')
    if old == new or paths[1].read_bytes() != new:
        raise ValueError('install the new fixture in both trees based on the old commit')
    reference = None
    results = {}
    try:
        for n in range(rounds + 1):
            tree = root / ('other' if n else 'src')
            for side in (('new', 'old') if n % 2 else ('old', 'new')):
                (tree / KIT).write_bytes(old if side == 'old' else new)
                target = scratch / 'cargo target'
                os.environ['CARGO_TARGET_DIR'] = str(target)
                calls.write_text('')
                label = side + ('-fixture' if n else '-fixture-prepare')
                with scripts(root, side):
                    go_test(root, tree, label, LOGS, 'aigit-logs', direct=side == 'old')
                compiled = calls.read_text().splitlines()
                print(json.dumps(dict(fixture=label, rustc=len(compiled),
                                      own=[line for line in compiled if 'aigit' in line])), flush=True)
                if bool(compiled) != (not n or side == 'old'):
                    raise AssertionError(('unexpected compiler invocations', compiled[:18]))
                binary = target / 'debug/aigit'
                version = subprocess.check_output([binary, '--version', '--json'], cwd=tree)
                if reference is None:
                    reference = version
                elif reference != version:
                    raise AssertionError(('wrong program', reference, version))
                if side == 'new':
                    for path in (binary, tree / 'target/go/aigit-logs'):
                        checksum = digest(path)
                        if checksum != results.setdefault(path.name, checksum):
                            raise AssertionError(('different fixture in new tree', path))
                shutil.rmtree(target)
    finally:
        os.environ.pop('CARGO_TARGET_DIR', None)
        for path in paths:
            path.write_bytes(new)


def compare(root, rounds, unit_rounds):
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name:
        scratch = Path(name)
        observe_python(scratch)
        calls = observe(scratch).with_suffix('.calls')
        fixture(root, scratch, calls, rounds)
        unit(root, scratch, unit_rounds)
    install_scripts(root, 'new')


if __name__ == '__main__':
    image = Path(sys.argv[1]).resolve()
    if not image.is_mount() or not (image / 'new/warm_client.rs').is_file():
        raise ValueError('expected a disposable trial volume with both drivers')
    compare(image, int(sys.argv[2]), int(sys.argv[3]))
