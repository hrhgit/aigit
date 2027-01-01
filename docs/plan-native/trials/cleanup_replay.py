"""Replay measured two-program requests in an isolated macOS volume. See cleanup-replay.md."""

import argparse
from fractions import Fraction
from functools import cache
import hashlib
import io
import itertools
import json
import os
from pathlib import Path
import resource
import shutil
import statistics
import subprocess
import tarfile
import tempfile
import time


SOURCES = ('aigit-plus/aigit-plugin-kit/src/glob.rs', 'aigit-plus/aigit-logs',
           'aigit-plus/aigit-go-kit', 'go.mod', 'go.sum')
SIGNATURE = 'Signature: 8a477f597d28d172789f06886806bc55\n'
NAMES = {'R': 'rust/' + hashlib.sha256(SOURCES[0].encode()).hexdigest(), 'G': 'go-link'}


def cpu_ns():
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return round((used.ru_utime + used.ru_stime) * 1e9)


def timed(args, cwd):
    cpu = cpu_ns()
    start = time.monotonic_ns()
    result = subprocess.run(args, cwd=cwd, stdout=subprocess.PIPE, check=True)
    wall = time.monotonic_ns() - start
    return result.stdout, (cpu_ns() - cpu, wall)


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def isolated(root):
    for name in list(os.environ):
        if name.startswith(('GIT_', 'AIGIT_', 'CARGO_')):
            os.environ.pop(name)
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
                      TMPDIR=str(root), GOENV='off', GOFLAGS='', GOTOOLCHAIN='local',
                      GOCACHE=str(root / 'go-cache'), GOMODCACHE=str(root / 'modules'),
                      GOPROXY='off', GOSUMDB='off', GOWORK='off', GOTELEMETRY='off',
                      CLANG_MODULE_CACHE_PATH=str(root / 'clang'))


def compile_one(root, name):
    output = root / 'out'
    output.unlink(missing_ok=True)
    links = root / 'links'
    if name == 'R':
        args = ['rustc', '--edition=2024', '--test', SOURCES[0], '-C', 'opt-level=2',
                '-C', 'strip=symbols', '-o', output]
    else:
        links.unlink(missing_ok=True)
        os.environ['REPLAY_LINKS'] = str(links)
        args = ['go', 'build', '-mod=readonly', '-trimpath', '-buildvcs=false',
                '-toolexec', f'"{root / "probe"}"', '-o', output, './aigit-plus/aigit-logs']
    _, cost = timed(args, root / 'src')
    if name == 'G' and links.read_text().splitlines() != ['link']:
        raise AssertionError('each Go miss must run one linker')
    return cost


def save_entry(key, directory, output, entry, hits, tick):
    lock = 'group' if key == 'R' else 'self'
    tag = dict(version=1, cost_ns=entry['wall_ns'], lock=lock, hits=hits)
    if output:
        directory.mkdir(parents=True)
        shutil.copy2(output, directory / 'program')
        if key == 'R':
            directory.parent.with_suffix('.lock').touch()
            (directory / 'record.json').write_text(json.dumps(dict(digest=entry['sha256'])))
        else:
            directory.with_suffix('.lock').touch()
            (directory / 'checksum').write_text(entry['sha256'] + '\n')
    marker = directory / 'CACHEDIR.TAG'
    marker.write_text(SIGNATURE + json.dumps(tag, separators=(',', ':')) + '\n')
    # Deterministic distinct ages even when two requests finish in the same second.
    for path in [*directory.iterdir(), directory]:
        os.utime(path, (tick, tick))
    return sum(path.stat().st_blocks * 512 for path in directory.iterdir())


def prepare(root, revision):
    source = root / 'src'
    archive = subprocess.check_output(['git', 'archive', revision, *SOURCES])
    download = Path(subprocess.check_output(['go', 'env', 'GOMODCACHE'], text=True).strip())
    root.mkdir()
    isolated(root)
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(source, filter='data')
    probe = root / 'probe'
    probe.write_text('''#!/bin/sh
case "$1:$2" in */link:-o) echo link >> "$REPLAY_LINKS" ;; esac
exec "$@"
''')
    probe.chmod(0o755)
    # The original module store is a read-only, offline source for two pinned modules.
    os.environ['GOPROXY'] = (download / 'cache/download').as_uri()
    entries = {}
    output = root / 'out'
    for name in 'RG':
        cold = compile_one(root, name)
        os.replace(output, root / name)
        test = (['--exact', 'tests::basic_and_globstar_matching'] if name == 'R'
                else ['--version', '--json'])
        subprocess.run([root / name, *test], cwd=source, check=True)
        entries[name] = dict(prepare_ns=cold, sha256=digest(root / name), samples=[])
    os.environ['GOPROXY'] = 'off'
    for pair in ['RG', 'GR', 'RG', 'GR', 'RG']:
        for name in pair:
            sample = compile_one(root, name)
            assert digest(output) == entries[name]['sha256']
            entries[name]['samples'].append(sample)
    for name, entry in entries.items():
        entry['cpu_ns'], entry['wall_ns'] = map(statistics.median, zip(*entry['samples']))
        with tempfile.TemporaryDirectory(dir=root) as scratch:
            directory = Path(scratch) / NAMES[name] / entry['sha256']
            entry['bytes'] = save_entry(name, directory, root / name, entry, 0, 1)
    result = json.dumps(entries)
    (root / 'measurements.json').write_text(result)
    print(result, flush=True)


def combinations(pool):
    return [''.join(items) for size in range(len(pool) + 1)
            for items in itertools.combinations(sorted(pool), size)]


def space(entries, kept):
    return sum(entries[name]['bytes'] for name in kept)


def best(entries, requests, room):
    """Cleanup.Offline.best restricted to independent, unpinned final outputs."""
    @cache
    def solve(index, ready):
        if index == len(requests):
            return 0, ()
        request = requests[index]
        paid = entries[request]['cpu_ns'] if request and request not in ready else 0
        pool = set(ready + request)
        candidates = []
        for kept in combinations(pool):
            if space(entries, kept) <= room:
                cpu, plan = solve(index + 1, kept)
                candidates.append((paid + cpu, (kept, *plan)))
        return min(candidates)

    return solve(0, 'GR')


def predict(ready, entries, policy, hits, ages, room, repeated):
    def rank(name):
        entry = entries[name]
        value = Fraction((1 + hits[name]) * entry['wall_ns'], entry['bytes'])
        priority = policy == 'feedback' and name in repeated and entry['bytes'] <= room
        return priority, value if policy in ('value', 'feedback') else 0, ages[name]

    while space(entries, ready) > room:
        if policy == 'group':
            ready.clear()
        else:
            ready.remove(min(ready, key=rank))


def fixture(root, repo, limit):
    shutil.copytree(root / 'src', repo, dirs_exist_ok=True)
    subprocess.run(['git', 'init', '-q', '--template=', '-b', 'main'], cwd=repo, check=True)
    with (repo / '.git/config').open('a') as config:
        config.write(f'[aigit-disk]\nidle = 0\nminFree = 0%\nmaxProjectSize = {limit}\n')


def clean(plugin, repo, preview=False):
    args = [plugin, 'clean', '--json']
    output, times = timed([*args, '-n'] if preview else args, repo)
    report = json.loads(output)
    if not report['ok'] or report.get('busy') or report['failed'] or report['tight']:
        raise AssertionError(report)
    return report, times


def trial(root, plugin, entries, label, trace, policy, fixed, room):
    requests = ['', *trace]  # Empty first batch, then one request per checkpoint.
    planning_cpu = time.process_time_ns()
    planning_wall = time.monotonic_ns()
    optimum, plan = best(entries, requests, room)
    planning = (time.process_time_ns() - planning_cpu, time.monotonic_ns() - planning_wall)
    with tempfile.TemporaryDirectory(dir=root) as name:
        repo = Path(name)
        fixture(root, repo, fixed + room)
        clean(plugin, repo)  # Initialize the cleaner's state before inserting the two entries.
        manual = policy == 'best'
        center = policy in ('old', 'group')
        base = repo / ('.git/aigit/replay' if center else '.git/aigit-build-cache/v1')
        paths = {k: base / NAMES[k] / entry['sha256'] for k, entry in entries.items()}
        hits = dict.fromkeys(entries, 0)
        ages = {'R': 1, 'G': 2}
        for key, directory in paths.items():
            size = save_entry(key, directory, root / key, entries[key], 0, ages[key])
            assert size == entries[key]['bytes']
        if policy == 'group':
            (base / 'CACHEDIR.TAG').write_text(SIGNATURE)
        scans = []
        measured = []
        if not manual:
            report, preview = clean(plugin, repo, True)
            assert all(p.exists() for p in paths.values())
            first = {Path(row['path']) for row in report['cleaned']}
            assert len(first) + len(report['kept']) == (1 if policy == 'group' else len(entries))
        misses = ''
        builds = []
        kept = []
        ready = set(entries)
        previous = set()
        repeated = set()
        start = time.monotonic_ns()
        cpu = time.process_time_ns() + cpu_ns()
        for index, key in enumerate(requests):
            if key:
                output = root / 'out'
                hit = key in ready
                if hit:
                    shutil.copyfile(paths[key] / 'program', output)
                    hits[key] += 1
                else:
                    misses += key
                    builds.append(compile_one(root, key))
                    hits[key] = 0
                    ready.add(key)
                assert digest(output) == entries[key]['sha256']
                ages[key] = index + 2
                size = save_entry(key, paths[key], None if hit else output, entries[key],
                                  hits[key], ages[key])
                assert size == entries[key]['bytes']
                if policy == 'group' and not (base / 'CACHEDIR.TAG').exists():
                    (base / 'CACHEDIR.TAG').write_text(SIGNATURE)
            if manual:
                for drop in ready.difference(plan[index]):
                    shutil.rmtree(paths[drop])
                ready = set(plan[index])
            else:
                report, times = clean(plugin, repo)
                scans.append(times)
                if index == 0:
                    assert {Path(row['path']) for row in report['cleaned']} == first
                pool = ready.copy()
                predict(ready, entries, policy, hits, ages, room, repeated)
                evicted = pool - ready
                repeated = previous & evicted
                previous = evicted
                measured.append(report['project']['bytes'])
                assert space(entries, ready) <= measured[-1] <= fixed + room
                count = int(bool(ready)) if policy == 'group' else len(ready)
                assert len(report['kept']) == count
            actual = {k for k, p in paths.items() if p.exists()}
            if actual != ready:
                raise AssertionError((policy, trace, index, actual, ready))
            kept.append(''.join(sorted(actual)))
        total = (time.process_time_ns() + cpu_ns() - cpu, time.monotonic_ns() - start)
        replay = sum(entries[k]['cpu_ns'] for k in misses)
        assert replay >= optimum and (not manual or replay == optimum)
        return dict(budget=label, limit=fixed + room, requests=trace, policy=policy,
                    misses=misses, kept=kept, reference_ns=replay, optimum_ns=optimum,
                    overall_ns=total, build_ns=builds, clean_ns=scans, project_bytes=measured,
                    plan_ns=planning if manual else None,
                    preview_ns=None if manual else preview)


def compare(root, plugin, repeats, baseline):
    isolated(root)
    example = {'R': dict(bytes=8, cpu_ns=300), 'G': dict(bytes=6, cpu_ns=20)}
    assert best(example, ['', 'R', 'G'], 8)[0] == 20
    assert best(example, ['', 'R', 'G'], 14)[0] == 0
    entries = json.loads((root / 'measurements.json').read_text())
    small, big = sorted(entry['bytes'] for entry in entries.values())
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        fixture(root, Path(tmp), 1 << 40)
        clean(plugin, Path(tmp))
        report, _ = clean(plugin, Path(tmp), True)
        fixed = report['project']['bytes']
    either = big + small // 2
    budgets = [('none', small // 2), ('small', (small + big) // 2),
               ('either', either), ('both', big + small + small // 2)]
    trials = [(label, 'RGRG', room) for label, room in budgets]
    trials.extend(('either', trace, either) for trace in ('GGG', 'GRGR', 'GGRR'))
    versions = dict(fixed=fixed, plugin_sha256=digest(plugin))
    policies = ['old', 'group', 'feedback', 'best']
    if baseline:
        versions['baseline_sha256'] = digest(baseline)
        policies.insert(2, 'value')
    print(json.dumps(versions), flush=True)
    for i in range(repeats):
        for label, trace, room in trials:
            for policy in policies if i % 2 == 0 else reversed(policies):
                cleaner = baseline if policy == 'value' else plugin
                row = trial(root, cleaner, entries, label, trace, policy, fixed, room)
                print(json.dumps(row), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path, help='directory on the disposable volume')
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--prepare', metavar='REVISION')
    mode.add_argument('--compare', metavar='DISK_PLUGIN', type=Path)
    parser.add_argument('--baseline', type=Path, help='optional cost-only disk plugin')
    parser.add_argument('--rounds', type=int, default=3)
    args = parser.parse_args()
    root = args.root.resolve()
    if root.parent == Path('/') or not root.parent.is_mount():
        parser.error('expected a dedicated trial volume')
    if args.rounds < 1:
        parser.error('at least one trial is required')
    if args.prepare:
        prepare(root, args.prepare)
    else:
        baseline = args.baseline.resolve(strict=True) if args.baseline else None
        compare(root, args.compare.resolve(strict=True), args.rounds, baseline)
