#!/usr/bin/env python3
"""Mac APFS experiment. Run under aigit test exec, see ../warm-copy.md."""

import argparse
import ctypes
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from warm_cargo_units import compose, plan_units
from warm_inputs import affected, differences, digest, index, settings, sources, synchronize, target_stamp
from warm_sparse import sparse_clone
from warm_units import clock, elapsed, named


def build_env(work):
    # Keep task/session variables out of the compiler and its build scripts.
    keys = ('PATH', 'HOME', 'USER', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN',
            'CARGO_HOME', 'SDKROOT', 'MACOSX_DEPLOYMENT_TARGET', 'DEVELOPER_DIR',
            'AIGIT_BUILD_COMMIT', 'AIGIT_BUILD_DIRTY', 'RUSTFLAGS', 'CARGO_INCREMENTAL')
    env = {key: os.environ[key] for key in keys if key in os.environ}
    env['TMPDIR'] = str(work.parent / '.tmp')
    env['CARGO_TARGET_DIR'] = str(work / 'target')
    env['CARGO_BUILD_BUILD_DIR'] = env['CARGO_TARGET_DIR']
    return env


def command(package):
    scope = ['-p', package] if package else ['--workspace']
    return ['cargo', 'test', '--locked', '--offline', '--message-format=json', *scope, '--no-run']


def run_cargo(work, package):
    start = clock()
    result = subprocess.run(command(package), cwd=work, env=build_env(work),
                            stdout=subprocess.PIPE, text=True)
    timing = elapsed(start)
    messages = [json.loads(line) for line in result.stdout.splitlines()]
    for msg in messages:
        if msg['reason'] == 'compiler-message':
            print(msg['message']['rendered'], file=sys.stderr)
    result.check_returncode()
    artifacts = [m for m in messages if m['reason'] == 'compiler-artifact']
    if not artifacts:
        raise ValueError('Cargo returned no artifacts')
    for item in artifacts:
        for filename in item['filenames']:
            path = Path(filename)
            if not path.resolve().is_relative_to(work / 'target') or not path.is_file():
                raise ValueError(f'unexpected build output: {path}')
    return artifacts, timing


def clone_path(tree, work):
    lib = ctypes.CDLL(None, use_errno=True)
    if lib.clonefile(os.fsencode(tree), os.fsencode(work), 0):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), tree)


def clone(tree, work, *, sparse=None, wanted=None):
    if sparse is not None:
        sparse_clone(tree, work, sparse, wanted, clone_path)
    else:
        clone_path(tree, work)
    # clonefile preserves regular-file times but refreshes directories. Cargo
    # watches whole source directories too (e.g. host-kit watches ../adapters).
    for parent, dirs, _ in os.walk(tree):
        folder = Path(parent)
        if folder == tree:
            dirs.remove('target')
        info = folder.stat()
        os.utime(work / folder.relative_to(tree), ns=(info.st_atime_ns, info.st_mtime_ns))


def record(work, config, files, artifacts):
    units, generated = index(work, artifacts, files)
    count, stamp = target_stamp(work / 'target')
    return dict(config=config, files=files, units=units, generated=generated,
                stamp=stamp, count=count + len(files))


def estimate(cache, changes, own):
    # Mac pilot, in seconds (derivation in warm-copy.md). Reading newly cloned
    # sources incurs work even if very few files need to be rewritten.
    dirty = affected(cache['units'], changes)
    copy = 0 if own else cache['count'] * 0.000076
    sync = len(changes) * 0.0004
    if not own:
        sync += len(cache['files']) * 0.000093
    build = len(dirty) * 0.28
    return dict(copy=copy, sync=sync, build=build, score=copy + sync + build,
                changed=len(changes), units=len(dirty),
                packages=sorted({u['package'] for u in dirty}))


def choose(root, own, candidates, config, wanted, per_unit):
    if candidates is None:
        candidates = sorted(p.parent.name for p in root.glob('*/record.json')
                            if not p.parent.name.startswith('.'))
    names = ([own] if own else []) + candidates
    scores = {}
    excluded = []
    best = None
    records = {}
    for name in dict.fromkeys(names):
        path = named(root, name)
        cache = json.loads((path / 'record.json').read_text())
        if cache['config'] != config:
            excluded.append(name)
            continue
        records[name] = cache
        changes = differences(cache['files'], wanted)
        scores[name] = estimate(cache, changes, name == own)
        if best is None or scores[name]['score'] < scores[best]['score']:
            best = name
    selection = None
    if per_unit and records:
        selection = plan_units(records, wanted)
        # When a single tree covers all hits, take its coherent set of
        # dependencies. Materialize only what the pending build needs.
        best = next((name for name, count in selection.costs.items()
                     if count == len(selection.rebuild)), next(iter(records)))
        if selection.costs[best] == len(selection.rebuild):
            selection.donors.clear()
    plan = dict(scores=scores, incompatible=excluded, selected=best)
    if selection:
        plan['units'] = selection.summary()
    print(json.dumps(plan), flush=True)
    return plan, records, selection


def prepare(work, cache, source, wanted):
    if cache is None:
        work.mkdir()
        synchronize(source, work, {}, wanted)
        return {}
    if sources(work, built=True) != cache['files']:
        raise ValueError('cached sources differ from the build record')
    for name, value in cache['generated'].items():
        if digest(work / name) != value:
            raise ValueError(f'changed generated input: {name}')
    changes = differences(cache['files'], wanted)
    dirty = affected(cache['units'], changes)
    markers = {work / unit['marker'] for unit in dirty}
    original = {p: p.stat().st_mtime_ns for p in markers}
    synchronize(source, work, cache['files'], wanted)
    return original


def report(artifacts):
    rebuilt = {a['package_id'] for a in artifacts if not a['fresh']}
    local = [p for p in rebuilt if p.startswith('path+')]
    tests = [a for a in artifacts if a['profile']['test'] and a['executable']]
    return dict(local=len(local), external=len(rebuilt) - len(local),
                tests=len(tests), fresh_tests=sum(a['fresh'] for a in tests))


def build(root, source, save, *, own=None, candidates=None, package=None, per_unit=False):
    """Save a successful build under a fresh name. Only an own cache is consumed."""
    root = root.resolve()
    source = source.resolve()
    if source.is_relative_to(root) or root.is_relative_to(source):
        raise ValueError('use separate input and cache trees')
    root.mkdir(exist_ok=True)
    # Keep another writer from replacing work during a build in this lane.
    with (root / '.warm-copy').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        start = clock()
        (root / '.tmp').mkdir(exist_ok=True)
        work = root / 'work'
        output = named(root, save)
        if output.exists() or os.path.lexists(work) or os.path.lexists(root / '.pending'):
            raise FileExistsError(f'check output {output} or interrupted build {work}')
        wanted = sources(source)
        config = settings(work, build_env(work), command(package), wanted)
        plan, records, selection = choose(root, own, candidates, config, wanted, per_unit)
        selected = plan['selected']
        cache = records.get(selected)
        stages = dict(plan=elapsed(start))
        try:
            step = clock()
            if selected:
                path = named(root, selected)
                if target_stamp(path / 'tree/target')[1] != cache['stamp']:
                    raise ValueError(f'cached build files changed: {path}')
                stages['verify'] = elapsed(step)
                step = clock()
                if selected == own:
                    (path / 'tree').rename(work)
                    (path / 'record.json').unlink()
                    path.rmdir()
                else:
                    clone(path / 'tree', work, sparse=cache if per_unit else None, wanted=wanted)
            stages['copy'] = elapsed(step)
            step = clock()
            markers = prepare(work, cache, source, wanted)
            stages['sync'] = elapsed(step)
            if selection and selection.donors:
                step = clock()
                compose(work, records, selection, wanted, clone_path)
                markers = {work / key: markers[work / key] for key in selection.rebuild}
                stages['compose'] = elapsed(step)
            artifacts, stages['cargo'] = run_cargo(work, package)
            for path, before in markers.items():
                if path.stat().st_mtime_ns == before:
                    raise ValueError(f'Cargo reused a stale unit: {path}')
            if sources(work, built=True) != wanted:
                raise ValueError('source changed during build')
            saved = record(work, config, wanted, artifacts)
            pending = root / '.pending'
            pending.mkdir()
            (pending / 'record.json').write_text(json.dumps(saved))
            work.rename(pending / 'tree')
            pending.rename(output)
        except BaseException:
            if (root / '.pending').exists():
                (root / '.pending').rename(root / f'.failed-save-{time.time_ns()}')
            if work.exists():
                work.rename(root / f'.failed-{time.time_ns()}')
            raise
        stages['total'] = elapsed(start)
        result = dict(save=save, counts=report(artifacts), stages=stages)
        print(json.dumps(result), flush=True)
        return plan, result, artifacts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path, help='dedicated APFS cache directory')
    parser.add_argument('source', type=Path, help='source export without .git or target')
    parser.add_argument('save', help='new cache name')
    parser.add_argument('--per-unit', action='store_true', help='fill misses in --own from donors')
    parser.add_argument('--own', help='private cache to consume if selected')
    parser.add_argument('--candidates', nargs='*', help='copy candidates (default: all saved)')
    parser.add_argument('-p', '--package', help='single package (default: whole workspace)')
    build(**vars(parser.parse_args()))


if __name__ == '__main__':
    main()
