"""Compare type checks with real builds on previous and unseen combinations."""

import argparse
from collections import Counter, defaultdict
from contextlib import contextmanager
import csv
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from posterior import choices, emit, extract, git, measure
from posterior_go import environment, replace, run_go, snapshot
from route_collect import KIT, packages
from route_hints import inspect, risk
from route_holdout import cases
from route_replay import DATA, code_flags, read_csv

TIP = '6ead21961ffba600f79c281d09387af308a6419f'


@contextmanager
def checker(binary, parent, root, package, paths):
    command = [binary, parent, package, *paths]
    with subprocess.Popen(command, cwd=root, env=environment(root), text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def check(mask):
            print(mask, file=proc.stdin, flush=True)
            value = proc.stdout.readline()
            if not value:
                raise RuntimeError((command, proc.wait()))
            answer = json.loads(value)
            if not isinstance(answer, bool):
                raise ValueError(answer)
            return answer

        try:
            # Load both versions fully before replacing any files on disk.
            if not check((1 << len(paths)) - 1):
                raise ValueError(('intact version failed type check', package, paths))
            yield check
        finally:
            proc.stdin.close()
        if proc.wait():
            raise RuntimeError((command, proc.returncode))


def unseen(original):
    # Excluded by the original two-existing-files rule, plus subsequent history.
    log = git('log', '--first-parent', '--reverse', '--no-renames', '--format=@@%H',
              '--name-status', TIP, '--', '*.go').decode()
    for section in log.split('@@')[1:]:
        commit, *lines = section.strip().splitlines()
        groups = defaultdict(list)
        for line in filter(None, lines):
            status, path = line.split('\t')
            if not path.endswith('_test.go') and not path.startswith('docs/'):
                groups[str(Path(path).parent)].append((status, path))
        for package, files in sorted(groups.items()):
            if (commit, package) in original or len(files) < 2:
                continue
            if any(status == 'M' for status, _ in files):
                yield commit, package, sorted(p for _, p in files)


def groups():
    original = set()
    for commit, package, paths in packages():
        original.add((commit, package))
        if package == KIT:
            yield 'kit', commit, package, paths, list(range(1 << len(paths)))
        else:
            yield 'other', commit, package, paths, [m for _, m in cases(paths)]
    for commit, package, paths in unseen(original):
        yield 'new', commit, package, paths, list(range(1 << len(paths)))


def baseline():
    hints = read_csv(DATA / 'route-hints.csv')
    previous = {(c, KIT, m): (int(row['build']), any(code_flags(hints[c, m])))
                for (c, m), row in read_csv(DATA / 'route-pairs.csv').items()}
    with (DATA / 'route-other.csv').open() as f:
        for row in csv.DictReader(f):
            key = row['commit'], row['package'], int(row['mask'])
            assert key not in previous
            previous[key] = int(row['build']), any(code_flags(row))
    return previous


def collect(binary, symbols, output, samples, previous):
    for group, commit, package, paths, masks in samples:
        emit(group=group, commit=commit, package=package, size=len(masks))
        with TemporaryDirectory() as tmp:
            parent, root = Path(tmp) / 'parent', Path(tmp) / 'new'
            extract(commit + '^', parent, package)
            extract(commit, root)
            versions = snapshot(parent, root, paths)
            entries = inspect(symbols, parent / package, root / package, paths)
            timing = {}
            with measure(timing, 'types'):
                with checker(binary, parent, root, package, paths) as check:
                    predictions = [check(m) for m in masks]
            # Complete all forecasts before comparing against the true builds.
            for mask, forecast in zip(masks, predictions, strict=True):
                if group == 'new':
                    replace(root, versions, choices(paths, mask))
                    built = run_go(root, ['build', '-o', os.devnull], ['./' + package])['ok']
                else:
                    built, _ = previous[commit, package, mask]
                control = mask == (1 << len(paths)) - 1
                assert not control or built
                output.writerow([group, commit, package, mask, int(control), int(any(risk(entries, mask))),
                                 int(not forecast), int(not built), *timing['types']])


def report(path, samples, previous):
    expected = {(g, c, p, m): (m == (1 << len(paths)) - 1)
                for g, c, p, paths, masks in samples for m in masks}
    counts, times = defaultdict(Counter), {}
    with path.open() as stream:
        for row in csv.DictReader(stream):
            g, c, p = row['group'], row['commit'], row['package']
            mask = int(row['mask'])
            assert expected.pop((g, c, p, mask)) == int(row['control'])
            timing = float(row['wall_ms']), float(row['cpu_ms'])
            assert times.setdefault((g, c, p), timing) == timing
            assert all(row[k] in ('0', '1') for k in ('names', 'types', 'failed'))
            fail = int(row['failed'])
            if g != 'new':
                assert previous.pop((c, p, mask)) == (1 - fail, int(row['names']))
            if int(row['control']):
                assert not fail and not int(row['types'])
                counts[g]['controls'] += 1
                continue
            counts[g].update(cases=1, failed=fail)
            for key in ('names', 'types'):
                if int(row[key]):
                    counts[g][key + ('_hit' if fail else '_false_alarm')] += 1
    assert not expected and not previous
    for g, count in counts.items():
        rows = [v for (name, _, _), v in times.items() if name == g]
        emit(group=g, **count, wall_ms=round(sum(w for w, _ in rows), 3),
             cpu_ms=round(sum(t for _, t in rows), 3))


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--collect', nargs=2, type=Path, metavar=('TYPES', 'SYMBOLS'))
    args = parser.parse_args()
    samples = list(groups())
    previous = baseline()
    if args.collect:
        with args.output.open('x', newline='', buffering=1) as stream:
            writer = csv.writer(stream, lineterminator='\n')
            writer.writerow(['group', 'commit', 'package', 'mask', 'control', 'names', 'types',
                             'failed', 'wall_ms', 'cpu_ms'])
            collect(*(p.resolve() for p in args.collect), writer, samples, previous)
    report(args.output, samples, previous)
