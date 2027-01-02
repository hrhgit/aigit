"""Check what tests in the incoming revision add to old-suite validation."""

import argparse
from collections import Counter
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from posterior import choices, emit, extract, git, measure
from posterior_go import replace, run_go
from route_collect import KIT
from route_speed import prepare, read, read_sources, validate
from route_types import checker

COMMIT = 'a3c0940a45e5ad4de2da35ec15fb568273138fb8'
TEST = 'TestSuccessfulAnswersMayCarryAMessageObject'


def replay(binary, folder):
    paths = [KIT + '/run.go']
    packages = ['./' + KIT]
    parent, root, versions = prepare(folder, COMMIT, paths)
    test = root / KIT / 'run_test.go'
    assert not test.exists()
    added = git('show', COMMIT + ':' + KIT + '/run_test.go')
    with checker(binary, parent, root, KIT, paths) as check:
        assert check(0) and check(1)
    for new in (False, True):
        replace(root, versions, paths if new else [])
        test.unlink(missing_ok=True)
        record = {}
        with measure(record, 'build_ms'):
            built = run_go(root, ['build', '-o', os.devnull], packages)
        assert built['ok']
        with measure(record, 'old_suite_ms'):
            old = run_go(root, ['test', '-count=1'], packages)
        assert old['ok']
        test.write_bytes(added)
        with measure(record, 'regression_ms'):
            result = run_go(root, ['test', '-count=1', '-run', '^' + TEST + '$'], packages)
        assert result['ok'] == new and not result['failed_packages']
        assert result['passed_tests'] == int(new)
        assert result['failed_tests'] == ([] if new else [TEST])
        emit(commit=COMMIT, new=new, old_passed=old['passed_tests'], regression=result, **record)


def classify(old, new):
    if old == new:
        return 'same'
    if old.items() <= new.items():
        return 'added_files'
    return 'modified'


def compare(root, old, new, mask, expected, order):
    # Measure exactly the joint pass/fail decision. If the combined suite
    # cannot build it gives no separate verdict for the old tests.
    group = classify(old, new)
    runs = {}
    timing = {}
    for policy in order:
        with measure(timing, policy):
            if policy == 'combined' and group == 'added_files':
                suites = [new]
            elif group == 'same':
                suites = [old]
            else:
                suites = [old, new]
            results = []
            for suite in suites:
                for name in (old.keys() | new.keys()) - suite.keys():
                    (root / KIT / name).unlink(missing_ok=True)
                for name, body in suite.items():
                    (root / KIT / name).write_bytes(body)
                results.append(run_go(root, ['test', '-count=1'], ['./' + KIT]))
            runs[policy] = results
    previous = runs['separate'][0]
    assert previous['ok'] and previous['passed_tests'] == expected, (mask, previous)
    current = runs['separate'][-1]
    assert current == runs['combined'][-1], (mask, runs)
    assert all(r['ok'] for r in runs['combined']) == current['ok'], (mask, runs)
    if current['failed_packages']:
        assert all(p.split(' ')[0] == 'github.com/hrhgit/aigit/' + KIT
                   for p in current['failed_packages']), current
    emit(group=group, mask=mask, old_passed=expected, first=order[0], **timing, **current)
    return current


def test_files(files):
    return {Path(p).name: data for p, data in files.items()
            if Path(p).parent == Path(KIT) and p.endswith('_test.go')}


def incoming(groups, program=None):
    totals = Counter()
    for commit, paths, winners, _, _ in groups:
        with TemporaryDirectory() as tmp:
            sources = read_sources(program, commit)
            parent, root, versions = prepare(Path(tmp), commit, paths, sources=sources)
            if sources is None:
                current = Path(tmp) / 'current'
                extract(commit, current, KIT)
                tests = {p.name: p.read_bytes() for p in (current / KIT).glob('*_test.go')}
                old = {p.name: p.read_bytes() for p in (parent / KIT).glob('*_test.go')}
            else:
                old, tests = map(test_files, sources)
            for name in old.keys() - tests.keys():
                (root / KIT / name).unlink()
            for name, body in tests.items():
                (root / KIT / name).write_bytes(body)
            control = run_go(root, ['test', '-count=1'], ['./' + KIT])
            assert control['ok'], (commit, control)
            emit(commit=commit, control=control['passed_tests'], candidates=len(winners))
            for mask in sorted(winners):
                replace(root, versions, choices(paths, mask))
                order = ['separate', 'combined']
                if totals['cases'] % 2:
                    order.reverse()
                result = compare(root, old, tests, mask, winners[mask], order)
                totals['cases'] += 1
                if result['failed_packages']:
                    totals['build_failed'] += 1
                elif result['failed_tests']:
                    totals['test_failed'] += 1
                else:
                    assert result['ok']
                    totals['passed'] += 1
    emit(**totals)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--binary', type=Path)
    action.add_argument('--winners', type=Path)
    parser.add_argument('--sources', type=Path, help='read each pair once for --winners with route_sources')
    args = parser.parse_args()
    if args.winners:
        incoming(validate(read(args.winners)), args.sources)
    else:
        with TemporaryDirectory() as tmp:
            replay(args.binary.resolve(), Path(tmp))
