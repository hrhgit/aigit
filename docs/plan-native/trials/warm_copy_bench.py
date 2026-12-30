#!/usr/bin/env python3
"""Paired warm_copy runs on four separately exported AIGit revisions."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

from warm_copy import build


def disk_objects(tree):
    result = {}
    for folder in (tree / 'target/debug/incremental').iterdir():
        if folder.name.split('-')[0] not in ('aigit_disk', 'all', 'bench_large'):
            continue
        for path in folder.rglob('*.o'):
            key = (folder.name, path.name)
            if key in result:
                raise ValueError(f'duplicate incremental object: {key}')
            result[key] = (path.stat().st_mtime_ns, hashlib.sha256(path.read_bytes()).digest())
    if not result:
        raise ValueError('missing incremental objects')
    return result


def used(root):
    os.sync()
    return shutil.disk_usage(root).used / 2**20


def measure(root, package, source, save, own=None, candidates=()):
    task = source.name == 'task'
    before = {}
    if task and package:
        for label in ([own] if own else []) + list(candidates):
            before[label] = disk_objects(root / label / 'tree')
    baseline = used(root)
    plan, result, artifacts = build(root, source, save, own=own,
                                    candidates=list(candidates), package=package)
    result['mib'] = used(root) - baseline
    selected = plan['selected']
    if own or candidates:
        if plan['incompatible'] or selected != min(plan['scores'], key=lambda n: plan['scores'][n]['score']):
            raise AssertionError(plan)
        if result['counts']['external']:
            raise AssertionError('unexpected third-party rebuild')
    elif any(a['fresh'] for a in artifacts):
        raise AssertionError('expected an empty target')
    tree = root / save / 'tree'
    if task:
        help_text = subprocess.check_output([tree / 'target/debug/aigit-disk', '--help'], text=True)
        if '清没人用的缓存' not in help_text:
            raise AssertionError('wrong program')
        if package:
            after = disk_objects(tree)
            initial = before[selected]
            result['objects'] = dict(total=len(initial), kept=sum(
                after.get(key) == value for key, value in initial.items()))
    elif save == 'noop' and result['counts']['local']:
        raise AssertionError('unchanged copy triggered rebuilds')
    result['plan'] = plan
    result['rebuilt'] = sorted({a['package_id'] for a in artifacts if not a['fresh']})
    result['units'] = sum(not a['fresh'] for a in artifacts)
    (root / f'{save}.json').write_text(json.dumps(result, indent=2))
    return selected


def compare_pair(root, lag):
    """Compare both builds' local dependency graphs and executed units (scripts included)."""
    # All four cold preparations finish before noop is saved. clonefile keeps
    # old timestamp files; only executed units get stamps after that cutoff.
    cutoff = (root / 'noop/record.json').stat().st_mtime_ns
    graphs = []
    executed = {}
    for label in (f'auto{lag}', f'alt{lag}'):
        result = json.loads((root / f'{label}.json').read_text())
        name = result['plan']['selected']
        meta = json.loads((root / label / 'record.json').read_text())
        units = meta['units']
        graph = {}
        changed = set()
        compiled = 0
        for unit in units.values():
            marker = unit['marker']
            graph[marker] = sorted(units[d]['marker'] for d in unit['deps'] if d in units)
            if (root / label / 'tree' / marker).stat().st_mtime_ns > cutoff:
                changed.add(marker)
                if not unit['run']:
                    compiled += 1
        if compiled != result['units'] or len(changed) != result['plan']['scores'][name]['units']:
            raise AssertionError(f'{label}: rebuild estimates, timestamps and Cargo disagree')
        graphs.append((meta['config'], meta['files'], meta['generated'], graph))
        executed[name] = changed
    if graphs[0] != graphs[1]:
        raise AssertionError(f'lag {lag}: different build inputs or dependency graphs')
    if not executed['main'] <= executed[f'own{lag}']:
        raise AssertionError(f'lag {lag}: copy had additional rebuilds')


def experiment(root, exports, task, package):
    root.mkdir()
    measure(root, package, exports / 'rev0', 'main')
    for lag in (1, 5, 10):
        measure(root, package, exports / f'rev{lag}', f'own{lag}')
    measure(root, package, exports / 'rev0', 'noop', candidates=['main'])
    for lag in (1, 5, 10):
        own = f'own{lag}'
        picked = measure(root, package, task, f'auto{lag}', own, ['main'])
        # Run the other arm only after committing to and executing the prediction.
        if picked == 'main':
            measure(root, package, task, f'alt{lag}', own)
        else:
            measure(root, package, task, f'alt{lag}', candidates=['main'])
        compare_pair(root, lag)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exports', type=Path, help='directory with rev0, rev1, rev5 and rev10')
    parser.add_argument('output', type=Path, help='new directory on a dedicated APFS volume')
    args = parser.parse_args()
    args.output.mkdir()
    task = args.output / 'task'
    shutil.copytree(args.exports / 'rev0', task)
    for name in ['lib.rs', 'main.rs']:
        path = task / 'aigit-plus/aigit-disk/src' / name
        text = path.read_text()
        if '清旧缓存' not in text:
            raise ValueError(f'task does not apply to {path}')
        path.write_text(text.replace('清旧缓存', '清没人用的缓存'))
    experiment(args.output / 'disk', args.exports, task, 'aigit-disk')
    experiment(args.output / 'all', args.exports, task, None)


if __name__ == '__main__':
    main()
