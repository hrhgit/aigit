"""Check Cargo packages with native dependencies on the disposable test volume."""

from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from warm_cost_check import digest, install_scripts, run, scripts
from warm_registry_check import exact_programs, observe


BUILD = ['cargo', 'test', '--locked', '-p', 'aigit-test', '--test', 'all', '--no-run']


def instruments(folder):
    observe(folder)
    # Ask Clang for its own cache diagnostics. Keep these separate from
    # compiler invocations and from messages that Cargo itself may replay.
    cc = folder / 'cc'
    cc.write_text(r'''#!/bin/sh
for input in "$@"; do
    if [ "$prior" = -o ]; then printf '%s\n' "$input" >> "$0.calls"; fi
    prior=$input
done
case " $* " in
    *' -fcache-compile-job '*' -o '*.o' -c '*)
        exec "$TRIAL_CC" -Rcompile-job-cache "$@" 2> "$0.remark.$$" ;;
esac
exec "$TRIAL_CC" "$@"
''')


def clear(folder):
    for name in ['cc.calls', 'rustc.calls', 'rustc.probes']:
        (folder / name).write_text('')
    for file in folder.glob('cc.remark.*'):
        file.unlink()


def observed(folder):
    diagnostics = Counter()
    for file in folder.glob('cc.remark.*'):
        diagnostics.update(re.findall(r'\[(-Rcompile-job-cache-[-a-z]+)\]', file.read_text()))
    cc = (folder / 'cc.calls').read_text().splitlines()
    return dict(rustc=len((folder / 'rustc.calls').read_text().splitlines()),
                probes=len((folder / 'rustc.probes').read_text().splitlines()),
                objects=sum(p.endswith('.o') for p in cc),
                links=sum(not p.endswith(('.o', '/flag_check', '/dev/null')) for p in cc),
                clang=diagnostics)


def header_check(root, folder):
    # Keep the synthetic header outside the real registry, including its
    # private copy in the benchmark. Exercise the absolute input path too.
    cargo = folder / 'cargo'
    crate = cargo / 'registry/src/index.crates.io-trial/tree-sitter-0.25.10'
    src = crate / 'src'
    src.mkdir(parents=True)
    source = src / 'trial.c'
    source.write_text('#include "value.h"\nint main(void) { return VALUE; }\n')
    header = src / 'value.h'
    header.touch()
    old = header.stat()
    env = dict(os.environ, AIGIT_WARM_COMMON=str(folder / 'common'),
               CARGO_HOME=str(cargo), CARGO_MANIFEST_DIR=str(crate), HOST='native', TARGET='native',
               CARGO_PKG_NAME='tree-sitter', CARGO_PKG_VERSION='0.25.10')
    wrapper = root / 'new/warm-cc'
    seen = {}
    for value in ('7', '7', '8', '@', '7'):
        header.write_text(f'#define VALUE {value}\n')
        os.utime(header, ns=(old.st_atime_ns, old.st_mtime_ns))
        clear(folder)
        target = crate / 'trial.o'
        target.unlink(missing_ok=True)
        args = ['-g', '-I', src, '-o', target, '-c', source]
        result = subprocess.run([wrapper, *args], env=env, cwd=crate)
        counts = observed(folder)
        print(json.dumps(dict(header=value, status=result.returncode, **counts)), flush=True)
        if counts['objects'] != 1:
            raise AssertionError('unexpected number of compiler requests')
        if value == '@':
            if result.returncode == 0 or target.exists():
                raise AssertionError('missed invalid header')
            continue
        result.check_returncode()
        actual = digest(target)
        subprocess.run([os.environ['TRIAL_CC'], *args], cwd=crate, check=True)
        if digest(target) != actual or seen.setdefault(value, actual) != actual:
            raise AssertionError('object differs from direct compilation')
        program = crate / 'check'
        subprocess.run([os.environ['TRIAL_CC'], target, '-o', program], cwd=crate, check=True)
        if subprocess.run([program], cwd=crate).returncode != int(value):
            raise AssertionError('wrong value from header')
    if seen['7'] == seen['8']:
        raise AssertionError('unchanged object after editing a header')


def native_products(target):
    files = {}
    for archive in target.glob('debug/build/*/*/out/*.a'):
        for file in [archive, *archive.parent.glob('*.o')]:
            files[archive.parent.parents[1].name, file.name] = (digest(file), file.stat().st_mode)
    if len(files) != 17 or sum(name.endswith('.a') for _, name in files) != 6:
        raise AssertionError(sorted(files))
    return files


def measure(root, folder, side, workspace, label, target):
    os.environ['CARGO_TARGET_DIR'] = str(target)
    clear(folder)
    with scripts(root, side):
        run(root, label, [(root / workspace, BUILD)])
    counts = observed(folder)
    print(json.dumps(dict(label=label, **counts)), flush=True)
    warm = side == 'new' and workspace == 'other'
    if warm and (counts['rustc'] or counts['links'] or counts['clang'] != {'-Rcompile-job-cache-hit': 11}):
        raise AssertionError(('unexpected compilation after move', counts))
    if not warm and not counts['rustc']:
        raise AssertionError('missing baseline compilation')
    if counts['objects'] != 11:
        raise AssertionError(counts)
    return native_products(target), exact_programs(target, 'aigit-test') if side == 'new' else None


def edits(root, folder, target, expected):
    tree = root / 'other'
    source = tree / 'aigit-plus/aigit-test/tests/exit_code.rs'
    original = source.read_bytes()
    alternate = original.replace(b'exit-pass-fail', b'exit-edited-id')
    comment = original + b'\n// another revision\n'
    try:
        with scripts(root, 'new'):
            for label, data, rustc, cc in [('comment', comment, 1, 0), ('changed', alternate, 1, 1),
                                           ('earlier', original + b'\n// changed again\n', 1, 0),
                                           ('reference', comment, 0, 0), ('return', original, 0, 0)]:
                source.write_bytes(data)
                clear(folder)
                run(root, 'native-' + label, [(tree, BUILD)])
                counts = observed(folder)
                print(json.dumps(dict(label=label, **counts)), flush=True)
                if (counts['rustc'], counts['links']) != (rustc, cc):
                    raise AssertionError(counts)
                if (exact_programs(target, 'aigit-test') != expected) != bool(cc):
                    raise AssertionError('unexpected program or debug symbols after edit')
    finally:
        source.write_bytes(original)


def system_cc(root, folder, target, direct):
    # The observer above deliberately changes the compiler path. Repeat with
    # Apple's real cc front end so the resolved compiler and SDK run together.
    (folder / 'cc').unlink()
    if shutil.which('cc') != '/usr/bin/cc':
        raise ValueError('this check requires the default Apple compiler')
    reference = None
    with scripts(root, 'new'):
        for tree in ('src', 'other'):
            shutil.rmtree(target)
            clear(folder)
            run(root, 'system-cc-' + tree, [(root / tree, BUILD)])
            counts = observed(folder)
            print(json.dumps(dict(label='system-cc-' + tree, **counts)), flush=True)
            if bool(counts['rustc']) != (tree == 'src') or native_products(target) != direct:
                raise AssertionError(('default compiler or SDK differs', counts))
            current = exact_programs(target, 'aigit-test')
            if reference is not None and current != reference:
                raise AssertionError('different native program or debug information after move')
            reference = current


def storage(root, rounds):
    # Same compiler, same arguments, same prepared store. Disable only the
    # post-success disk sharing calls in the disposable copy.
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name, scripts(root, 'new'):
        folder = Path(name)
        target = folder / 'target for objects'
        os.environ['CARGO_TARGET_DIR'] = str(target)
        run(root, 'share-prepare', [(root / 'src', BUILD)])
        control = native_products(target)
        expected = sorted(p.stat().st_size for a in target.glob('debug/build/*/*/out/*.a')
                          for p in [a, *a.parent.glob('*.o')])
        wrapper = root / 'other/.aigit/warm-ar'
        original = wrapper.read_text()
        disabled = original.replace('"$AIGIT_WARM_CLIENT"', '""')
        try:
            for n in range(rounds):
                for enabled in ((True, False) if n % 2 else (False, True)):
                    wrapper.write_text(original if enabled else disabled)
                    shutil.rmtree(target)
                    label = 'share-on' if enabled else 'share-off'
                    result = run(root, label, [(root / 'other', BUILD)])
                    if native_products(target) != control:
                        raise AssertionError('sharing changed an object or archive')
                    sizes = sorted(result.get('shared_bytes', []))
                    if sizes != (expected if enabled else []):
                        raise AssertionError(('wrong files shared', sizes, expected))
        finally:
            wrapper.write_text(original)


def compare(root, rounds):
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name:
        folder = Path(name)
        instruments(folder)
        header_check(root, folder)
        target = folder / 'first'
        direct, _ = measure(root, folder, 'old', 'src', 'old-native-prepare', target)
        shutil.rmtree(target)
        native, programs = measure(root, folder, 'new', 'src', 'new-native-prepare', target)
        if direct != native:
            raise AssertionError(('different outputs', direct.keys() ^ native.keys(),
                                  [k for k, v in direct.items() if native.get(k) != v]))
        shutil.rmtree(target)
        target = folder / 'second target'
        for n in range(rounds):
            for side in (('old', 'new') if n % 2 == 0 else ('new', 'old')):
                if target.exists():
                    shutil.rmtree(target)
                actual, outputs = measure(root, folder, side, 'other', side + '-native-empty', target)
                if actual != direct or (side == 'new' and programs != outputs):
                    raise AssertionError('changed object, archive, executable or debug information')
        if rounds % 2 == 0:
            shutil.rmtree(target)
            measure(root, folder, 'new', 'other', 'native-reset', target)
        edits(root, folder, target, programs)
        system_cc(root, folder, target, direct)
    install_scripts(root, 'new')


if __name__ == '__main__':
    image = Path(sys.argv[1]).resolve()
    if not image.is_mount() or not (image / 'new/warm-cc').is_file():
        raise ValueError('expected a disposable volume with both sets of scripts')
    experiment = {(): compare, ('--storage',): storage}[tuple(sys.argv[3:])]
    experiment(image, int(sys.argv[2]))
