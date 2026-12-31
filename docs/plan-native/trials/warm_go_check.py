"""Compare fresh outputs, native Go reuse and composed binaries on AIGit exports."""

import argparse
import json
from pathlib import Path
import shutil
import tempfile

from warm_go import build, run
from warm_inputs import digest
from warm_units import clock, elapsed

PACKAGES = ['./aigit-plus/aigit-files', './aigit-plus/aigit-logs']


def binaries(folder):
    return {path.name: digest(path) for path in (folder / 'bin').iterdir()}


def trial(root, source, name, donors=(), cache=None):
    result = build(root, source, name, PACKAGES, donors, cache=cache)
    print(json.dumps({k: v for k, v in result.items() if k != 'actions'}), flush=True)
    if donors and result['linked'] != result['selection']['floor']:
        raise AssertionError(result)
    return binaries(root / name)


def native(root, source, resident):
    # Stage the old outputs outside the timer. Go can keep a matching binary.
    with tempfile.TemporaryDirectory(dir=root) as directory:
        scratch = Path(directory)
        shutil.copytree(root / resident / 'bin', scratch / 'bin')
        start = clock()
        _, ran = run(source, root / '.cache', scratch, PACKAGES)
        print(json.dumps(dict(save='native-' + resident, total=elapsed(start),
                              compiled=len(ran['build']), linked=len(ran['link']))), flush=True)
        return binaries(scratch)


def check(root, left, right, tasks, lags):
    trial(root, left, 'left')
    trial(root, right, 'right')
    for index, task in enumerate(tasks):
        label = f'task{index}'
        combined = trial(root, task, label, ['left', 'right'])
        fresh = trial(root, task, label + '-fresh')
        old = native(root, task, 'left')
        cold = trial(root, task, label + '-cold', cache=root / ('.cold' + str(index)))
        if not combined == fresh == old == cold:
            raise AssertionError(f'{label}: executable differs from cold build')
    for lag, source in zip((1, 5, 10), lags, strict=True):
        label = f'lag{lag}'
        trial(root, source, label)
        old = native(root, tasks[0], label)
        combined = trial(root, tasks[0], label + '-both', [label, 'left', 'right'])
        if not old == combined == binaries(root / 'task0-cold'):
            raise AssertionError(f'{label}: executable differs from cold build')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('left', type=Path)
    parser.add_argument('right', type=Path)
    parser.add_argument('tasks', type=Path, nargs='+')
    parser.add_argument('--lags', type=Path, nargs=3, required=True)
    check(**vars(parser.parse_args()))
