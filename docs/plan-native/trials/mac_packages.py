"""Run prebuilt unit and integration programs from Cargo's artifact list."""

import json
from pathlib import Path
import re
import sys
import time

from mac_measure import Trial, archive, environment, check_disk

PACKAGES = ['store', 'plugin-kit', 'files', 'web', 'crosscheck', 'graph']


def tests(root, package):
    folder = root / 'ready'
    debug = folder / 'debug'
    env = environment(folder)
    env['CARGO'] = '/usr/bin/false'  # An unexpected build must surface in the test result.
    for path in debug.glob('aigit*'):
        if path.is_file():
            env['CARGO_BIN_EXE_' + path.name] = str(path)
    items = []
    for line in (folder / 'cargo.log').read_text().splitlines():
        if not line.startswith('{'):
            continue
        row = json.loads(line)
        if not row.get('executable') or not row['profile']['test']:
            continue
        manifest = Path(row['manifest_path']).parent
        if manifest.name == 'aigit-' + package:
            relative = Path(row['executable']).relative_to(root)
            binary = folder.joinpath(*relative.parts[1:])
            items.append((row['target']['name'], binary))
            env['CARGO_MANIFEST_DIR'] = str(manifest)
    if not items:
        raise ValueError(package)
    return sorted(items), env


def execute(trial, entries, env, prefix=(), filters=(), repeats=1):
    seconds = wall = 0
    longest = (0, '')
    failures = []
    passed = 0
    for name, binary in entries * repeats:
        log = trial.root / f'{trial.label}-{trial.index}-{name}.log'
        with log.open('w') as out:
            start = time.monotonic()
            proc = trial.spawn([*prefix, binary, *filters], env['CARGO_MANIFEST_DIR'], env, out)
            seconds += trial.wait(proc)
            took = time.monotonic() - start
        wall += took
        longest = max(longest, (took, name))
        result = log.read_text(errors='replace')
        match = re.search(r'test result: \w+\. (\d+) passed; (\d+) failed;', result)
        if not match:
            raise RuntimeError(f'incomplete test output: {log}')
        passed += int(match[1])
        if proc.returncode:
            cases = re.findall(r'^test (.+?) \.\.\. FAILED$', result, re.M)
            if not cases or len(cases) != int(match[2]):
                raise RuntimeError(f'unidentified failure: {log}')
            failures.extend(cases)
    if not (passed or failures):
        raise RuntimeError('no matching tests')
    if trial.tree.peaks['rustc']:
        raise RuntimeError('unexpected compilation in timed test')
    return dict(wall=round(wall, 4), seconds=round(seconds, 4), cores=round(seconds / wall, 4),
                longest=round(longest[0], 4), program=longest[1], passed=passed, failed=failures)


def sweep(root, index):
    offset = index % len(PACKAGES)
    order = PACKAGES[offset:] + PACKAGES[:offset]
    for package in (order if index % 2 == 0 else reversed(order)):
        if index == 0 and any(r['label'] == 'cores-' + package and r['index'] == 0
                              and not r['conflicts'] and not r['failed'] for r in archive(root)):
            continue
        entries, env = tests(root, package)
        result = None
        while result is None:
            trial = Trial(root, 'cores-' + package, index)
            result = trial.run(lambda t: execute(t, entries, env))
        if result['failed']:
            raise RuntimeError(package + ' failed')


if __name__ == '__main__':
    check_disk()
    for index in sys.argv[2:]:
        sweep(Path(sys.argv[1]).resolve(strict=True), int(index))
