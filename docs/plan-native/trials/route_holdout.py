"""Apply the frozen source hints to other packages, then check with the real Go build."""

import argparse
import csv
from itertools import combinations
from pathlib import Path
import os
from tempfile import TemporaryDirectory

from posterior import choices, emit, extract, measure
from posterior_go import replace, run_go, snapshot
from route_collect import KIT, packages
from route_hints import inspect, risk


def cases(paths):
    full = (1 << len(paths)) - 1
    for n in (0, 1, 2):
        for unavailable in combinations(range(len(paths)), n):
            yield n, full - sum(1 << i for i in unavailable)


def run(binary, output):
    for commit, package, paths in packages():
        if package == KIT:
            continue
        with TemporaryDirectory() as tmp:
            parent, root = Path(tmp) / 'parent', Path(tmp) / 'new'
            extract(commit + '^', parent, package)
            extract(commit, root)
            versions = snapshot(parent, root, paths)
            timing = {}
            with measure(timing, 'scan'):
                entries = inspect(binary, parent / package, root / package, paths)
            # Freeze all the hints before seeing the first result in the group.
            guesses = [(n, m, risk(entries, m)) for n, m in cases(paths)]
            emit(commit=commit, package=package, paths=paths)
            for n, mask, hint in guesses:
                replace(root, versions, choices(paths, mask))
                with measure(timing, 'build'):
                    result = run_go(root, ['build', '-o', os.devnull], ['./' + package])
                if not n and not result['ok']:
                    raise RuntimeError(('unchanged target failed', commit, package))
                output.writerow([commit, package, n, mask, *hint, int(result['ok']),
                                 *timing['scan'], *timing['build']])


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    with args.output.open('x', newline='', buffering=1) as stream:
        writer = csv.writer(stream, lineterminator='\n')
        writer.writerow(['commit', 'package', 'blocked', 'mask', 'missing', 'duplicates',
                         'fields', 'build', 'setup_wall', 'setup_cpu', 'build_wall', 'build_cpu'])
        run(args.binary.resolve(), writer)
