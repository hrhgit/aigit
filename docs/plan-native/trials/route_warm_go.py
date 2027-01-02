"""Compare search and Go warm reuse in an isolated temporary Git repository."""

import argparse
from collections import Counter
import hashlib
import json
import platform
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import route_speed
from posterior import choices, emit, git, measure
from posterior_go import environment, replace
from route_collect import batches
from route_expand import extra_paths


HERE = Path(__file__).resolve().parents[3]
BASELINE = Path(__file__).with_name('testdata') / 'route-adaptive.csv'
POLICIES = ('names', 'warm', 'adaptive', 'adaptive_warm')


def tags(root):
    directory = root / '.git/aigit-build-cache/v1/go-link'
    result = {}
    for tag in directory.glob('*/CACHEDIR.TAG'):
        result[tag.parent.name] = json.loads(tag.read_text().splitlines()[-1])['hits']
    return result


def setup(root, *, client=False):
    subprocess.run(['git', 'init', '-q', str(root)], check=True, env=environment(root))
    (root / '.aigit').mkdir()
    for file in (HERE / '.aigit').glob('warm*'):
        if file.is_file():
            shutil.copy2(file, root / '.aigit' / file.name)
    common = git('rev-parse', '--path-format=absolute', '--git-common-dir').decode().strip()
    cache = Path(common) / 'aigit-build-cache/v1'
    local = root / '.git/aigit-build-cache/v1'
    if client:
        # Same selection as .aigit/warm, but initially no saved Go executables.
        source = root / '.aigit/warm_client.rs'
        name = hashlib.sha256(source.read_bytes()).hexdigest()
        entry = Path('rust-client') / platform.machine() / name
        copy = Path(shutil.copytree(cache / entry, local / entry))
        program = hashlib.sha256((copy / 'program').read_bytes()).hexdigest()
        if program != (copy / 'checksum').read_text().strip():
            raise ValueError('warm client checksum mismatch')
        return
    source = cache / 'go-link'
    dest = local / 'go-link'
    dest.parent.mkdir(parents=True)
    if source.exists():
        # APFS clone where available, retaining independent writable records.
        subprocess.run(['/bin/cp', '-cR', str(source), str(dest)], check=True)


def clear_fixture(root):
    for path in root.iterdir():
        if path.name in ('.git', '.aigit'):
            continue
        if path.is_dir():
            shutil.rmtree(path)
        else:
            path.unlink()


def execute(root, args, packages, warm, calls):
    env = environment(root)
    if warm:
        env.pop('AIGIT_WARM_BUILD', None)
    env['AIGIT_WARM_TRACE'] = '1'
    command = ['go', *args, '-json', '-buildvcs=false', *packages]
    if warm:
        command = ['sh', '.aigit/warm', *command]
    before = tags(root) if warm else {}
    record = dict(kind=args[0], warm=warm)
    with measure(record, 'time'):
        proc = subprocess.run(command, cwd=root, env=env, capture_output=True)
    after = tags(root) if warm else {}
    events = [json.loads(line) for line in proc.stdout.splitlines()]
    failed_tests = sorted(e['Test'] for e in events if e['Action'] == 'fail' and 'Test' in e)
    failures = sorted({e['ImportPath'] for e in events if e['Action'] == 'build-fail'})
    passed = sum(e['Action'] == 'pass' and 'Test' in e for e in events)
    ran = sum(e['Action'] == 'run' and 'Test' in e for e in events)
    record.update(ok=proc.returncode == 0, passed=passed, ran=ran,
                  link_hits=sum(max(0, hits - before.get(key, hits)) for key, hits in after.items()),
                  link_saves=len(after.keys() - before.keys()))
    calls.append(record)
    if proc.returncode and not (failures or failed_tests):
        raise RuntimeError((command, proc.stdout[-1500:], proc.stderr[-1500:]))
    if failures and args[0] == 'build':
        assert all(any(pkg.endswith(path[1:]) for path in packages) for pkg in failures), failures
    if not proc.returncode and args[0] == 'test':
        assert passed and ran, (command, proc.stdout[-1000:])
    return dict(ok=proc.returncode == 0, failed_packages=failures,
                failed_tests=failed_tests, passed_tests=passed,
                tests=sorted(e['Test'] for e in events if e['Action'] == 'pass' and 'Test' in e))


def client_pairs(output, program=None):
    # Fix the selected source combinations and pay Go's initial package cost
    # before timing either runner. Swap order for both the first and repeat pair.
    number = 0
    with output.open('x', buffering=1) as stream:
        for commit, paths, winners, _, _ in route_speed.validate(route_speed.read(BASELINE)):
            with TemporaryDirectory() as tmp:
                sources = route_speed.read_sources(program, commit)
                _, root, versions = route_speed.prepare(Path(tmp).resolve(), commit, paths, sources=sources)
                setup(root, client=True)
                for mask, expected in sorted(winners.items()):
                    replace(root, versions, choices(paths, mask))
                    command = ['test', '-count=1']
                    packages = ['./' + route_speed.KIT]
                    control = execute(root, command, packages, False, [])
                    assert control['ok'] and control['passed_tests'] == expected
                    calls = []
                    order = (False, True) if number % 2 == 0 else (True, False)
                    for warm in (*order, *reversed(order)):
                        result = execute(root, command, packages, warm, calls)
                        assert result == control and calls[-1]['ran'] == expected
                    row = dict(commit=commit, mask=mask, passed=expected, calls=calls)
                    stream.write(json.dumps(row) + '\n')
                    number += 1


def report_client(output):
    expected = {(r['commit'], r['mask']): r['passed'] for r in route_speed.read(BASELINE)}
    totals = [Counter() for _ in range(4)]
    with output.open() as stream:
        for line in stream:
            row = json.loads(line)
            assert expected.pop((row['commit'], row['mask'])) == row['passed']
            calls = row['calls']
            assert len(calls) == 4 and calls[0]['warm'] != calls[2]['warm']
            for pair in range(2):
                runs = calls[2 * pair:2 * pair + 2]
                assert {c['warm'] for c in runs} == {False, True}
                for call in runs:
                    assert call['kind'] == 'test'
                    assert call['ok'] and call['ran'] == call['passed'] == row['passed']
                    stat = totals[2 * pair + int(call['warm'])]
                    stat.update(cases=1, wall_ms=call['time'][0], cpu_ms=call['time'][1],
                                passed=call['passed'], hits=call['link_hits'], saves=call['link_saves'])
    assert not expected, expected
    for i, stat in enumerate(totals):
        emit(pair=i // 2 + 1, warm=bool(i % 2), **{k: round(v, 3) for k, v in stat.items()})


def collect(output, binary, symbols, *, program=None, client=False):
    with TemporaryDirectory() as temp, output.open('x', newline='', buffering=1) as stream:
        folder = Path(temp).resolve()
        root = folder / 'new'
        setup(root, client=client)

        def prepare(_, commit, paths):
            clear_fixture(root)
            shutil.rmtree(folder / 'before', ignore_errors=True)
            return route_speed.prepare(folder, commit, paths, sources=sources)

        for commit, original in batches():
            paths = original + [p for p, _ in extra_paths(commit)]
            timing = {}
            with measure(timing, 'read_ms'):
                sources = route_speed.read_sources(program, commit)
            if sources:
                emit(commit=commit, **timing)
            # Prepare the ordinary Go cache for this historical package.
            _, _, versions = prepare(folder, commit, paths)
            replace(root, versions, choices(paths, (1 << len(paths)) - 1))
            preheat = execute(root, ['test', '-count=1'], ['./' + route_speed.KIT], False, [])
            assert preheat['ok']
            for index in range(len(original)):
                answers = set()
                offset = index % len(POLICIES)
                order = POLICIES[offset:] + POLICIES[:offset]
                for position, policy in enumerate(order):
                    calls = []

                    def run(work, args, packages):
                        return execute(work, args, packages, 'warm' in policy, calls)

                    record = {}
                    with measure(record, 'total'):
                        mask = route_speed.search(folder, commit, paths, index,
                                                  'adaptive' if 'adaptive' in policy else 'names',
                                                  binary, symbols, record, prepare_case=prepare, run=run)
                    counts = record['counts']
                    answers.add((mask, counts['passed']))
                    row = dict(commit=commit, index=index, position=position,
                               policy=policy, mask=mask, stops=len(paths) - 1 - mask.bit_count(),
                               build=counts['build'], test=counts['test'], checked=counts['checked'],
                               rejected=len(record['rejected']), passed=counts['passed'],
                               wall_ms=record['total'][0], cpu_ms=record['total'][1],
                               prep_wall_ms=record['prepare'][0], prep_cpu_ms=record['prepare'][1],
                               calls=calls)
                    stream.write(json.dumps(row) + '\n')
                assert len(answers) == 1, (commit, index, answers)
            emit(commit=commit, cases=len(original))
            # Repeat exactly the same candidate in the same directory.
            _, _, versions = prepare(folder, commit, paths)
            replace(root, versions, choices(paths, (1 << len(paths)) - 1))
            repeat = []
            for warm in (False, False, True, True):
                execute(root, ['test', '-count=1'], ['./' + route_speed.KIT], warm, repeat)
            emit(commit=commit, repeat=repeat)


def report(output):
    expected = {(r['commit'], r['index']): (r['mask'], r['passed']) for r in route_speed.read(BASELINE)}
    groups = {}
    with output.open() as stream:
        for line in stream:
            row = json.loads(line)
            groups.setdefault((row['commit'], row['index']), []).append(row)
    assert groups.keys() == expected.keys()
    totals = {}
    for key, rows in groups.items():
        assert len(rows) == len(POLICIES)
        assert {r['policy'] for r in rows} == set(POLICIES)
        assert {(r['mask'], r['passed']) for r in rows} == {expected[key]}, key
        for row in rows:
            calls = row['calls']
            assert sum(c['kind'] == 'test' for c in calls) == row['test']
            assert sum(c['kind'] == 'build' for c in calls) == row['build']
            assert all(c['warm'] == ('warm' in row['policy']) for c in calls)
            last = calls[-1]
            assert last['kind'] == 'test' and last['ok']
            assert last['ran'] == last['passed'] == row['passed']
            stat = totals.setdefault(row['policy'], Counter())
            for field in ('wall_ms', 'cpu_ms', 'prep_wall_ms', 'prep_cpu_ms', 'build',
                          'test', 'checked', 'rejected'):
                stat[field] += float(row[field])
            for call in calls:
                stat.update({k: call[k] for k in ('ran', 'passed', 'link_hits', 'link_saves')})
                stat['command_wall_ms'] += call['time'][0]
                stat['command_cpu_ms'] += call['time'][1]
                stat['failed_commands'] += not call['ok']
    for policy, stat in totals.items():
        emit(policy=policy, cases=len(groups), **{k: round(v, 3) for k, v in stat.items()})


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--sources', type=Path, help='read each pair once with route_sources')
    parser.add_argument('--clean-store', action='store_true', help='start collection with only the warm client')
    action = parser.add_mutually_exclusive_group()
    action.add_argument('--collect', nargs=2, type=Path)
    action.add_argument('--client', action='store_true', help='collect paired test-program timings')
    action.add_argument('--report-client', action='store_true', help='summarize paired timings')
    args = parser.parse_args()
    if args.collect:
        collect(args.output, *(p.resolve() for p in args.collect), program=args.sources, client=args.clean_store)
    if args.client:
        client_pairs(args.output, args.sources)
    if args.client or args.report_client:
        report_client(args.output)
    else:
        report(args.output)
