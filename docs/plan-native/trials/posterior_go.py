"""Select all multi-source Go landings and measure every file combination."""

import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from posterior import (SHARED, choices, clean_env, emit, extract, history, measure, merge,
                       report_cost)


def environment(root):
    return dict(clean_env(), CARGO_NET_OFFLINE='true', CARGO_TARGET_DIR=str(root / 'target'),
                AIGIT_WARM_BUILD='0', GOPROXY='off', GOTOOLCHAIN='local', GOWORK='off')


def run_go(root, args, packages):
    command = ['go', *args, '-json', '-buildvcs=false', *packages]
    proc = subprocess.run(command, cwd=root, capture_output=True, env=environment(root))
    events = [json.loads(line) for line in proc.stdout.splitlines()]
    failures = sorted({e['ImportPath'] for e in events if e['Action'] == 'build-fail'})
    failed_tests = sorted(e['Test'] for e in events if e['Action'] == 'fail' and 'Test' in e)
    count = sum(e['Action'] == 'pass' and 'Test' in e for e in events)
    if proc.returncode and not (failures or failed_tests):
        raise RuntimeError((command, proc.stdout[-1500:], proc.stderr))
    if failures and args[0] == 'build':
        assert all(any(pkg.endswith(path[1:]) for path in packages) for pkg in failures), failures
    if not proc.returncode and args[0] == 'test':
        assert count, (command, proc.stdout)
    return dict(ok=proc.returncode == 0, failed_packages=failures, failed_tests=failed_tests,
                passed_tests=count)


def replace(root, versions, selected):
    for path, (old, new) in versions.items():
        target = root / path
        data = new if path in selected else old
        if data is None:
            target.unlink(missing_ok=True)
        else:
            target.write_bytes(data)


def snapshot(before, after, paths):
    def read(path):
        return path.read_bytes() if path.exists() else None
    return {p: (read(before / p), read(after / p)) for p in paths}


def package_graph(root, packages):
    # All changed source files in this fixture exist in the merged checkout.
    # The full toolchain still runs independently on every combination below.
    fields = 'ImportPath,Name,Dir,Export,Imports,GoFiles,CgoFiles,EmbedFiles,SFiles'
    raw = subprocess.check_output(['go', 'list', '-deps', '-export', '-buildvcs=false',
                                   '-json=' + fields, *packages], cwd=root, env=environment(root), text=True)
    decoder = json.JSONDecoder()
    at = 0
    while at < len(raw):
        if raw[at].isspace():
            at += 1
            continue
        pkg, at = decoder.raw_decode(raw, at)
        yield pkg


def quick_compile(root, paths, versions, packages, temp):
    # Replay the package graph in dependency order. Recompile any intermediate
    # importer too. Only reuse an output if every relevant input bit agrees.
    env = environment(root)
    compiler = subprocess.check_output(['go', 'tool', '-n', 'compile'], cwd=root, env=env,
                                       text=True).strip()
    graph, inputs, exports = {}, {}, {}
    for pkg in package_graph(root, packages):
        name = pkg['ImportPath']
        if pkg.get('Export'):
            exports[name] = pkg['Export']
        files = [Path(pkg['Dir']) / p for p in pkg.get('GoFiles', [])]
        affected = sum(1 << i for i, p in enumerate(paths) if root / p in files)
        for dep in pkg.get('Imports', []):
            affected |= inputs.get(dep, 0)
        if affected:
            assert not any(pkg.get(k) for k in ('CgoFiles', 'EmbedFiles', 'SFiles')), name
            graph[name] = (pkg['Name'], files)
            inputs[name] = affected
    masks = range(1 << len(paths))
    assert all(any(key & (1 << i) for key in inputs.values()) for i in range(len(paths)))
    cache, passed = {}, []
    cfg = temp / 'importcfg'
    for mask in masks:
        replace(root, versions, choices(paths, mask))
        available = {name: path for name, path in exports.items() if name not in graph}
        for name, (kind, files) in graph.items():
            key = name, mask & inputs[name]
            if key not in cache:
                cfg.write_text(''.join(f'packagefile {k}={v}\n' for k, v in available.items()))
                archive = temp / f'unit-{len(cache)}.a'
                command = [compiler, '-pack', '-p', 'main' if kind == 'main' else name,
                           '-importcfg', cfg, '-o', archive, *(p for p in files if p.exists())]
                result = subprocess.run(command, cwd=root, capture_output=True, env=env)
                # go tool compile uses exit 2 on a source error. Treat this
                # as a prediction and verify it with go build below.
                if result.returncode not in (0, 2):
                    raise RuntimeError((name, mask, result.returncode, result.stdout, result.stderr))
                cache[key] = archive if not result.returncode else None
            if cache[key] is None:
                break
            available[name] = cache[key]
        else:
            passed.append(mask)
    return dict(predicted=passed, units=len(cache))


def experiment(temp, commit, paths, merged, conflicts):
    root, previous = temp / 'source', temp / 'parent'
    packages = sorted({'./' + str(Path(p).parent) for p in paths})
    timings = {}
    with measure(timings, 'prep'):
        # Package tests can use the historical Cargo workspace and Lean traces.
        if not root.exists():
            extract(merged, root)
            if conflicts:
                extract(SHARED, root, *sorted(conflicts))
        extract(SHARED, previous, *packages)
        versions = snapshot(previous, root, paths)
        tests = {str(p.relative_to(folder)) for folder in (root, previous)
                 for package in packages for p in (folder / package).glob('*_test.go')}
        suites = {p: pair for p, pair in snapshot(previous, root, tests).items()
                  if pair[0] != pair[1]}
        assert all(old != new for old, new in versions.values())
    emit(commit=commit, tree=merged, paths=paths, tests=sorted(suites), **timings)
    with measure(timings, 'quick_ms'):
        prediction = quick_compile(root, paths, versions, packages, temp)
    emit(commit=commit, **prediction, quick_ms=timings['quick_ms'])
    rows = []
    for mask in range(1 << len(paths)):
        row = dict(mask=mask)
        with measure(row, 'compile_ms'):
            replace(root, versions, choices(paths, mask))
            row['compile'] = run_go(root, ['build', '-o', os.devnull], packages)
        if row['compile']['ok']:
            for name, selected in [('before', set()), ('after', set(suites))]:
                if name == 'after' and not suites:
                    row[name] = row['before']
                    continue
                with measure(row, name + '_ms'):
                    replace(root, suites, selected)
                    row[name] = run_go(root, ['test', '-count=1'], packages)
        emit(commit=commit, **row)
        rows.append(row)
    for stage in ('compile', 'before', 'after'):
        allowed = {r['mask'] for r in rows if stage in r and r[stage]['ok']}
        if stage == 'compile':
            assert set(prediction['predicted']) == allowed, (prediction, allowed)
        if stage != 'after':
            assert 0 in allowed and len(rows) - 1 in allowed, (commit, stage, allowed)
        emit(commit=commit, stage=stage, passed=sorted(allowed),
             measured=report_cost(rows, stage + '_ms'))
    replace(root, versions, set(versions))
    replace(root, suites, set(suites))


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    tree, conflicts = merge()
    with TemporaryDirectory() as temp:
        for commit, changes in history().items():
            production = sorted(p for p in changes if p.endswith('.go') and not p.endswith('_test.go'))
            if len(production) < 2:
                continue
            assert conflicts.isdisjoint(production)
            folder = Path(temp).resolve()
            experiment(folder, commit, production, tree, conflicts)
