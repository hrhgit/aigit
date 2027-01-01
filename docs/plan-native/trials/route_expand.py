"""Allow additions and deletions to wait too. Check every strictly better alternative."""

import argparse
from collections import Counter
from itertools import combinations
from math import comb
from pathlib import Path
from tempfile import TemporaryDirectory

from posterior import choices, emit, git
from posterior_go import replace, run_go
from route_collect import KIT, batches, prepare
from route_replay import DATA, read_csv


def extra_paths(commit):
    diff = git('diff', '--no-renames', '--name-status', '--diff-filter=AD', commit + '^',
               commit, '--', KIT).decode()
    for line in diff.splitlines():
        status, path = line.split('	')
        if str(Path(path).parent) == KIT and path.endswith('.go') and not path.endswith('_test.go'):
            yield path, status


def best(paths, fixed, blocked, known, check):
    # Within a tie, try previously checked combinations before any new ones.
    remaining = [i for i in range(len(paths)) if i != blocked]
    for count in range(len(paths)):
        for stops in combinations(remaining, count):
            if all(i < fixed for i in stops):
                mask = (1 << fixed) - 1 - (1 << blocked) - sum(1 << i for i in stops)
                if known[mask]:
                    return stops
        for stops in combinations(remaining, count):
            if any(i >= fixed for i in stops):
                mask = (1 << len(paths)) - 1 - (1 << blocked) - sum(1 << i for i in stops)
                if check(mask):
                    return stops
    raise ValueError(('no passing combination', paths[blocked]))


def expand(data):
    totals = Counter()
    for commit, original in batches():
        additional = dict(extra_paths(commit))
        paths = original + list(additional)
        known = {m: int(data[commit, m]['direct']) for m in range(1 << len(original))}
        measured = {}
        with TemporaryDirectory() as folder:
            root = Path(folder)
            versions = prepare(root, commit, original)
            for path, status in additional.items():
                if status == 'A':
                    versions[path] = None, (root / path).read_bytes()
                else:
                    versions[path] = git('show', commit + '^:' + path), None

            def check(mask):
                if mask not in measured:
                    replace(root, versions, choices(paths, mask))
                    result = run_go(root, ['test', '-count=1'], ['./' + KIT])
                    measured[mask] = result['ok']
                    emit(commit=commit, mask=mask, passed=result['ok'], tests=result['passed_tests'])
                return measured[mask]

            for i, path in enumerate(original):
                previous = max((m.bit_count() for m in known if known[m] and not m & (1 << i)),
                               default=None)
                stops = best(paths, len(original), i, known, check)
                if previous is not None:
                    assert len(stops) <= len(original) - 1 - previous
                totals.update(cases=1, available=len(paths) - 1, extra_stops=len(stops))
                totals['minimum_calls'] += 1 + sum(comb(len(paths) - 1, j) for j in range(len(stops)))
                totals[f'stop_{len(stops)}'] += 1
                emit(commit=commit, blocked=path, before=None if previous is None else
                     len(original) - 1 - previous, stopped=[paths[j] for j in stops])
            totals.update(new_tests=len(measured))
    emit(**totals)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--pairs', type=Path, default=DATA / 'route-pairs.csv')
    expand(read_csv(parser.parse_args().pairs))
