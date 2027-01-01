"""Measure screening and direct tests on historical Go source combinations."""

import argparse
from collections import defaultdict
import csv
from pathlib import Path
import os
import tempfile

from posterior import choices, emit, extract, git, measure
from posterior_go import replace, run_go

TIP = '8411c74237d18d4f26ba4d29f15df60b41e4ee59'
KIT = 'aigit-plus/aigit-go-kit'


def packages():
    log = git('log', '--first-parent', '--reverse', '--no-renames', '--format=@@%H',
              '--name-status', TIP, '--', '*.go').decode()
    for section in log.split('@@')[1:]:
        commit, *lines = section.strip().splitlines()
        groups = defaultdict(list)
        for line in filter(None, lines):
            status, path = line.split('\t')
            if status == 'M' and not path.endswith('_test.go'):
                groups[str(Path(path).parent)].append(path)
        for package, paths in sorted(groups.items()):
            if len(paths) >= 2:
                yield commit, package, sorted(paths)


def batches():
    for commit, package, paths in packages():
        if package == KIT:
            yield commit, paths


def prepare(root, commit, paths):
    extract(commit, root)
    parent = commit + '^'
    names = git('ls-tree', '--name-only', parent, '--', KIT + '/').decode().splitlines()
    tests = [p for p in names if p.endswith('_test.go')]
    if not tests:
        raise ValueError(('missing parent tests', commit))
    for test in (root / KIT).glob('*_test.go'):
        test.unlink()
    extract(parent, root, *tests)
    return {p: (git('show', parent + ':' + p), (root / p).read_bytes()) for p in paths}


def observe(root, order):
    record = {}
    packages = ['./' + KIT]
    for action in order:
        opts = ['build', '-o', os.devnull] if action == 'build' else ['test', '-count=1']
        with measure(record, action + '_ms'):
            result = run_go(root, opts, packages)
        record[action] = result['ok']
        if action == 'direct':
            record['tests'] = result['passed_tests']
            record['failed'] = result['failed_tests']
        if action == 'build' and record[action]:
            with measure(record, 'after_ms'):
                record['after'] = run_go(root, ['test', '-count=1'], packages)['ok']
    if record['direct'] and not record['build']:
        raise RuntimeError(('invalid filter', record))
    if record['build'] and record['direct'] != record['after']:
        raise RuntimeError(('unstable validation', record))
    return record


def collect(cache, output):
    # Both routes share the warmed dependency cache. The first pair, which
    # can populate package entries, is kept apart from the crossover pairs.
    os.environ['GOCACHE'] = str(cache)
    for commit, paths in batches():
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            versions = prepare(root, commit, paths)
            emit(commit=commit, paths=paths, phase='start')
            for mask in range(1 << len(paths)):
                replace(root, versions, choices(paths, mask))
                order = ['direct', 'build'] if mask % 2 else ['build', 'direct']
                pairs = [observe(root, sequence) for sequence in (order, order[::-1], order)]
                if len({(r['build'], r['direct'], r['tests']) for r in pairs}) != 1:
                    raise RuntimeError(('inconsistent pairs', commit, mask, pairs))
                output.writerow([commit, mask, int(pairs[0]['build']), int(pairs[0]['direct']),
                                 pairs[0]['tests'], *measurements(pairs)])
            emit(commit=commit, phase='finished')


def measurements(pairs):
    for row in pairs:
        for key in ('direct_ms', 'build_ms', 'after_ms'):
            yield from row.get(key, ('', ''))


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    columns = [f'{phase}_{action}_{unit}' for phase in ('first', 'reverse', 'repeat')
               for action in ('direct', 'build', 'after') for unit in ('wall', 'cpu')]
    with tempfile.TemporaryDirectory() as cache, args.output.open('x', newline='', buffering=1) as stream:
        writer = csv.writer(stream, lineterminator='\n')
        writer.writerow(['commit', 'mask', 'build', 'direct', 'tests', *columns])
        collect(Path(cache).resolve(), writer)
