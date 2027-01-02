"""Time one conflict at a time on the expanded menu, including checkout and cleanup."""

import argparse
from collections import Counter, defaultdict
from contextlib import ExitStack
import csv
from itertools import combinations
import os
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory

from posterior import choices, emit, extract, measure
from posterior_go import replace, run_go, snapshot
from route_collect import KIT, batches
from route_expand import extra_paths
from route_hints import inspect, risk
from route_sources import read_pair, write_files
from route_types import checker


FIELDS = ('commit index trial pos policy mask stops build test passed checked rejected '
          'prep_wall prep_cpu wall cpu').split()


# These ten historical packages read shared samples from the Rust kit.
INPUTS = (KIT, 'go.mod', 'go.sum', 'aigit-plus/aigit-plugin-kit/samples')


def read_sources(program, commit):
    return read_pair(program, commit, [KIT], INPUTS) if program else None


def prepare(folder, commit, paths, *, sources=None):
    before, root = folder / 'before', folder / 'new'
    if sources is None:
        extract(commit, root, *INPUTS)
        extract(commit + '^', before, KIT)
    else:
        old, new = sources
        write_files(before, old)
        write_files(root, new)
    for test in (root / KIT).glob('*_test.go'):
        test.unlink()
    for test in (before / KIT).glob('*_test.go'):
        (root / KIT / test.name).write_bytes(test.read_bytes())
    return before, root, snapshot(before, root, paths)


def levels(size, blocked):
    available = ((1 << size) - 1) ^ (1 << blocked)
    other = [i for i in range(size) if i != blocked]
    for n in range(size):
        yield sorted(available ^ sum(1 << i for i in subset) for subset in combinations(other, n))


def search(folder, commit, paths, blocked, policy, binary, symbols, result, *,
           prepare_case=prepare, run=run_go):
    with measure(result, 'prepare'):
        before, root, versions = prepare_case(folder, commit, paths)
    counts = Counter()
    rejected = set()
    result['rejected'] = rejected
    result['counts'] = counts
    menu = levels(len(paths), blocked)

    def test(mask, screen=False):
        replace(root, versions, choices(paths, mask))
        if screen:
            counts['build'] += 1
            if not run(root, ['build', '-o', os.devnull], ['./' + KIT])['ok']:
                return False
        counts['test'] += 1
        answer = run(root, ['test', '-count=1'], ['./' + KIT])
        if answer['ok']:
            counts['passed'] = answer['passed_tests']
        return answer['ok']

    if policy in ('names', 'adaptive'):
        entries = inspect(symbols, before / KIT, root / KIT, paths)
        # Keep exactly the same order on both routes. Pay for the type
        # checker only if we would otherwise launch another suspect build.
        with ExitStack() as stack:
            check = None
            for layer in menu:
                ranked = sorted((any(risk(entries, m)), m) for m in layer)
                for suspect, mask in ranked:
                    if policy == 'adaptive' and suspect and counts['build']:
                        if check is None:
                            replace(root, versions, set(paths))
                            check = stack.enter_context(checker(binary, before, root, KIT, paths))
                        counts['checked'] += 1
                        if not check(mask):
                            rejected.add(mask)
                            continue
                        suspect = False
                    if test(mask, suspect):
                        return mask
    else:
        (first,) = next(menu)
        if test(first):
            return first
        # Only after the first failure pay for loading types, once per search.
        replace(root, versions, set(paths))
        with checker(binary, before, root, KIT, paths) as check:
            for layer in menu:
                for mask in layer:
                    counts['checked'] += 1
                    if not check(mask):
                        rejected.add(mask)
                    elif test(mask):
                        return mask
    raise RuntimeError(('no result', commit, paths[blocked], policy))


def collect(binary, symbols, writer, alternative):
    for commit, original in batches():
        paths = original + [p for p, _ in extra_paths(commit)]
        emit(commit=commit, paths=paths)
        # Preheat the same dependency cache. This run is not a timed case.
        with TemporaryDirectory() as tmp:
            _, root, _ = prepare(Path(tmp), commit, paths)
            warm = run_go(root, ['test', '-count=1'], ['./' + KIT])
            assert warm['ok']
        for index, path in enumerate(original):
            orders = [('names', alternative), (alternative, 'names')]
            if index % 2:
                orders.reverse()
            answers = set()
            for trial, order in enumerate(orders):
                for pos, policy in enumerate(order):
                    record = {}
                    with measure(record, 'total'):
                        with TemporaryDirectory() as tmp:
                            mask = search(Path(tmp), commit, paths, index, policy, binary, symbols, record)
                    counts = record['counts']
                    assert not mask & (1 << index)
                    answers.add(mask.bit_count())
                    writer.writerow([commit, index, trial, pos, policy, mask, len(paths) - 1 - mask.bit_count(),
                                     counts['build'], counts['test'], counts['passed'], counts['checked'],
                                     ' '.join(map(str, sorted(record['rejected']))),
                                     *record['prepare'], *record['total']])
            assert len(answers) == 1, (commit, path, answers)


def read(path):
    with path.open() as stream:
        rows = []
        for row in csv.DictReader(stream):
            row['rejected'] = set(map(int, row['rejected'].split()))
            for field in ('index', 'trial', 'pos', 'mask', 'stops', 'build', 'test', 'passed', 'checked'):
                row[field] = int(row[field])
            for field in ('prep_wall', 'prep_cpu', 'wall', 'cpu'):
                row[field] = float(row[field])
            rows.append(row)
    return rows


def validate(rows):
    by_case = defaultdict(list)
    policies = {r['policy'] for r in rows}
    assert policies in ({'names', 'types'}, {'names', 'adaptive'})
    orders = {(p, i) for p in policies for i in (0, 1)}
    for row in rows:
        by_case[row['commit'], row['index']].append(row)
    for commit, original in batches():
        paths = original + [p for p, _ in extra_paths(commit)]
        winners, failures, skipped = {}, set(), set()
        for index in range(len(original)):
            cases = by_case.pop((commit, index))
            assert len(cases) == 4
            for field in ('trial', 'pos'):
                assert {(r['policy'], r[field]) for r in cases} == orders
            assert len({(r['trial'], r['pos']) for r in cases}) == 4
            assert len({r['stops'] for r in cases}) == 1
            if 'adaptive' in policies:
                assert len({r['mask'] for r in cases}) == 1
                baseline = next(r for r in cases if r['policy'] == 'names')
            for row in cases:
                mask = row['mask']
                assert row['passed'] > 0 and row['test'] > 0
                assert winners.setdefault(mask, row['passed']) == row['passed']
                menu = levels(len(paths), index)
                better = {m for _ in range(row['stops']) for m in next(menu)}
                failures.update(better)
                layer = next(menu)
                assert mask in layer
                if row['policy'] == 'types':
                    tried = better.union(layer[:layer.index(mask)])
                    assert row['checked'] == len(tried) and row['build'] == 0
                    assert row['rejected'] <= tried and mask not in row['rejected']
                    assert row['test'] + len(row['rejected']) == len(tried) + 1
                elif row['policy'] == 'adaptive':
                    assert row['build'] == min(1, baseline['build'])
                    assert row['checked'] + row['build'] == baseline['build']
                    assert row['rejected'] <= better.union(layer) - {mask}
                    assert len(row['rejected']) <= row['checked']
                    assert row['test'] == baseline['test']
                else:
                    assert row['policy'] == 'names' and not row['rejected'] and not row['checked']
                skipped.update(row['rejected'])
        assert not winners.keys() & (failures | skipped)
        yield commit, paths, winners, failures, skipped
    assert not by_case


def audit(groups):
    # Independent actual tests of all winners, all strictly better alternatives,
    # and any additional candidates filtered out on the winning layer.
    counts = Counter()
    for commit, paths, winners, better, skipped in groups:
        emit(commit=commit, winners=len(winners), better=len(better), skipped=len(skipped))
        with TemporaryDirectory() as tmp:
            _, root, versions = prepare(Path(tmp), commit, paths)
            for mask in sorted(winners.keys() | better | skipped):
                replace(root, versions, choices(paths, mask))
                result = run_go(root, ['test', '-count=1'], ['./' + KIT])
                if mask in winners:
                    assert result['ok'] and result['passed_tests'] == winners[mask], (commit, mask, result)
                    counts['verified_winners'] += 1
                    continue
                assert not result['ok'], (commit, mask, result)
                if mask in skipped:
                    pkg = 'github.com/hrhgit/aigit/' + KIT
                    failed = {p.split(' ')[0] for p in result['failed_packages']}
                    assert failed == {pkg} and not result['failed_tests'], (commit, mask, result)
                    counts['verified_skips'] += 1
                counts['verified_failures'] += 1
    emit(**counts)


def report(rows):
    for label, sample in [('all', rows), ('first', [r for r in rows if r['pos'] == 0]),
                          ('second', [r for r in rows if r['pos'] == 1]),
                          ('stop_0', [r for r in rows if r['stops'] == 0]),
                          ('stop_1', [r for r in rows if r['stops'] == 1]),
                          ('stop_more', [r for r in rows if r['stops'] > 1])]:
        for policy in ('names', 'types', 'adaptive'):
            part = [r for r in sample if r['policy'] == policy]
            if not part:
                continue
            wall = [r['wall'] for r in part]
            totals = {k: round(sum(r[k] for r in part), 3) for k in
                      ('prep_wall', 'prep_cpu', 'wall', 'cpu', 'build', 'test', 'passed', 'checked')}
            emit(group=label, policy=policy, cases=len(part), median_ms=round(median(wall), 3),
                 worst_ms=max(wall), rejected=sum(len(r['rejected']) for r in part), **totals)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--collect', nargs=2, type=Path, metavar=('TYPES', 'SYMBOLS'))
    parser.add_argument('--alternative', choices=['types', 'adaptive'], default='types')
    parser.add_argument('--audit', action='store_true')
    args = parser.parse_args()
    if args.collect:
        with args.output.open('x', newline='', buffering=1) as stream:
            writer = csv.writer(stream, lineterminator='\n')
            writer.writerow(FIELDS)
            collect(*(p.resolve() for p in args.collect), writer, args.alternative)
    records = read(args.output)
    groups = list(validate(records))
    report(records)
    if args.audit:
        cost = {}
        with measure(cost, 'audit_ms'):
            audit(groups)
        emit(**cost)
