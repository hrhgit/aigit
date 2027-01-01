"""Compare search and Go warm reuse in an isolated temporary Git repository."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import route_speed
from posterior import choices, emit, measure
from posterior_go import environment
from route_collect import batches
from route_expand import extra_paths


HERE = Path(__file__).resolve().parents[3]
POLICIES = ('names', 'warm', 'adaptive', 'adaptive_warm')


def tags(root):
    directory = root / '.git/aigit-build-cache/v1/go-link'
    result = {}
    for tag in directory.glob('*/CACHEDIR.TAG'):
        result[tag.parent.name] = json.loads(tag.read_text().splitlines()[-1])['hits']
    return result


def setup(root):
    root.mkdir()
    subprocess.run(['git', 'init', '-q', str(root)], check=True)
    (root / '.aigit').mkdir()
    for file in (HERE / '.aigit').glob('warm*'):
        if file.is_file():
            shutil.copy2(file, root / '.aigit' / file.name)
    common = subprocess.check_output(
        ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'],
        cwd=HERE, text=True).strip()
    source = Path(common) / 'aigit-build-cache/v1/go-link'
    dest = root / '.git/aigit-build-cache/v1/go-link'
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
    if not proc.returncode and args[0] == 'test':
        assert passed and ran, (command, proc.stdout[-1000:])
    return dict(ok=proc.returncode == 0, failed_packages=failures,
                failed_tests=failed_tests, passed_tests=passed)


def collect(output, binary, symbols):
    original_prepare = route_speed.prepare
    with TemporaryDirectory() as temp, output.open('x', newline='', buffering=1) as stream:
        folder = Path(temp).resolve()
        root = folder / 'new'
        setup(root)
        def prepare(_, commit, paths):
            clear_fixture(root)
            shutil.rmtree(folder / 'before', ignore_errors=True)
            return original_prepare(folder, commit, paths)
        route_speed.prepare = prepare
        for commit, original in batches():
            paths = original + [p for p, _ in extra_paths(commit)]
            # Prepare the ordinary Go cache for this historical package.
            _, _, versions = prepare(folder, commit, paths)
            from posterior_go import replace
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
                    route_speed.run_go = run
                    record = {}
                    with measure(record, 'total'):
                        mask = route_speed.search(folder, commit, paths, index,
                                                  'adaptive' if 'adaptive' in policy else 'names',
                                                  binary, symbols, record)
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
            clear_fixture(root)
            _, _, versions = prepare(folder, commit, paths)
            replace(root, versions, choices(paths, (1 << len(paths)) - 1))
            repeat = []
            for warm in (False, False, True, True):
                execute(root, ['test', '-count=1'], ['./' + route_speed.KIT], warm, repeat)
            emit(commit=commit, repeat=repeat)
    route_speed.prepare = original_prepare


def report(output):
    groups = {}
    with output.open() as stream:
        for line in stream:
            row = json.loads(line)
            groups.setdefault((row['commit'], row['index']), []).append(row)
    totals = {}
    for key, rows in groups.items():
        assert len(rows) == len(POLICIES)
        assert {r['policy'] for r in rows} == set(POLICIES)
        assert len({(r['mask'], r['passed']) for r in rows}) == 1, key
        for row in rows:
            calls = row['calls']
            assert sum(c['kind'] == 'test' for c in calls) == row['test']
            assert sum(c['kind'] == 'build' for c in calls) == row['build']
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
    parser.add_argument('--collect', nargs=2, type=Path)
    args = parser.parse_args()
    if args.collect:
        collect(args.output, *(p.resolve() for p in args.collect))
    report(args.output)
