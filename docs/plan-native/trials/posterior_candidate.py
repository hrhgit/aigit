"""Check the inferred candidate from the historical fork in an isolated tree."""

from collections import Counter
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from posterior import SHARED, emit, extract, git, history, measure
from posterior_go import environment, run_go
from posterior_warm import run


def checkout(root, merged, held, changed):
    # All held paths in this fixture existed on both sides. Build from the
    # AIGit preview, then verify every selected file against its Git object.
    extract(merged, root)
    extract(SHARED, root, *sorted(held))
    expected = {}
    for rev, paths in [(SHARED, held), (merged, changed - held)]:
        entries = git('ls-tree', '-z', rev, '--', *sorted(paths)).split(b'\0')
        for entry in filter(None, entries):
            meta, name = entry.split(b'\t')
            mode, kind, blob = meta.split()
            assert kind == b'blob' and mode in (b'100644', b'100755')
            path = name.decode()
            assert bool((root / path).stat().st_mode & 0o111) == (mode == b'100755')
            expected[path] = blob
    assert set(expected) == changed, changed - set(expected)
    actual = git('hash-object', '--no-filters', *(root / path for path in expected)).splitlines()
    assert actual == list(expected.values())


def rust_packages(root, selected):
    output = subprocess.check_output(['cargo', 'metadata', '--offline', '--no-deps',
                                      '--format-version', '1'], cwd=root, env=environment(root))
    # A test can live outside the crate that declares it (Go plugin tests).
    owners = {}
    for pkg in json.loads(output)['packages']:
        owners[Path(pkg['manifest_path']).parent] = pkg['name']
        for target in pkg['targets']:
            owners[Path(target['src_path']).resolve().with_suffix('')] = pkg['name']
    packages = set()
    for path in selected:
        if not path.endswith('.rs'):
            continue
        source = (root / path).with_suffix('')
        owner = next((owners[p] for p in [source, *source.parents] if p in owners), None)
        assert owner, path
        packages.add(owner)
    return sorted(packages)


def check(temp):
    root = temp / 'candidate'
    cost = {}
    with measure(cost, 'selection_ms'):
        merged, conflicts, extra = run(temp / 'probe', 'screen')
    with measure(cost, 'checkout_ms'):
        held = conflicts | extra
        touches = Counter(p for files in history().values() for p in files)
        checkout(root, merged, held, set(touches))
        changed = set(git('diff', '--name-only', '--no-renames', SHARED, merged).decode().splitlines())
        selected = changed - held
        assert changed <= set(touches)
        same = set(touches) - changed
        emit(held=sorted(held), held_edits=sum(touches[p] for p in held), unchanged=sorted(same),
             selected=len(selected), selected_edits=sum(touches[p] for p in selected))
    rust = rust_packages(root, selected)
    go = sorted({'./' + str(Path(p).parent) for p in selected if p.endswith('.go')})
    with measure(cost, 'cargo_ms'):
        args = ['cargo', 'check', '--all-targets', '--locked', '--offline', '--quiet']
        for package in rust:
            args.extend(['-p', package])
        result = subprocess.run(args, cwd=root, env=environment(root))
    emit(rust=rust, status=result.returncode, **cost)
    with measure(cost, 'go_ms'):
        tests = run_go(root, ['test', '-count=1'], go)
    emit(go=go, result=tests, **cost)
    assert not result.returncode and tests['ok']


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    sys.dont_write_bytecode = True
    with TemporaryDirectory(dir='/tmp') as folder:
        # The Codex mock server needs a short Unix socket path on macOS.
        os.environ['TMPDIR'] = folder
        check(Path(folder).resolve())
