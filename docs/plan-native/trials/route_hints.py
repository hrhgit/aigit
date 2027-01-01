"""Collect package-name hints and earlier co-edits without reading the outcome file."""

import argparse
from collections import Counter
import csv
from itertools import combinations
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from posterior import extract, git, measure
from route_collect import KIT, TIP, batches


def prior_pairs():
    log = git('log', '--first-parent', '--reverse', '--no-renames', '--format=@@%H',
              '--name-only', TIP, '--', KIT).decode()
    pairs = set()
    for section in log.split('@@')[1:]:
        commit, *lines = section.strip().splitlines()
        yield commit, pairs.copy()
        touched = sorted(p for p in lines if p.endswith('.go') and str(Path(p).parent) == KIT)
        pairs.update(combinations(touched, 2))


def inspect(binary, old, new, paths):
    raw = subprocess.check_output([binary, old, new], text=True)
    parent, current = map(json.loads, raw.splitlines())
    before = current.copy()
    for path in paths:
        name = Path(path).name
        before[name] = parent.get(name, {})
    pool = set()
    members = set()
    for version in (before, current):
        for file in version.values():
            pool.update(file.get('Defines') or [])
            members.update(file.get('Members') or [])
    # Precompute contributions once. The selected files are the only ones
    # that can switch. Other files, including additions, stay on the new side.
    optional = {Path(path).name: i for i, path in enumerate(paths)}
    entries = []
    for name in sorted(before.keys() | current.keys()):
        versions = []
        for source in (before, current):
            info = source.get(name, {})
            versions.append((info.get('Defines') or [], pool.intersection(info.get('Uses') or []),
                             info.get('Members') or [], members.intersection(info.get('Selects') or [])))
        entries.append((optional.get(name), versions))
    return entries


def risk(entries, mask):
    declared = Counter()
    used = set()
    members = set()
    selects = set()
    for bit, versions in entries:
        use_new = bit is None or bool(mask & (1 << bit))
        names, references, fields, accesses = versions[use_new]
        declared.update(names)
        used.update(references)
        members.update(fields)
        selects.update(accesses)
    missing = len(used - declared.keys())
    duplicates = sum(count > 1 for count in declared.values())
    return missing, duplicates, len(selects - members)


def collect(binary, output):
    history = dict(prior_pairs())
    for commit, paths in batches():
        with TemporaryDirectory() as folder:
            old, new = (Path(folder) / suffix for suffix in ('old', 'new'))
            extract(commit + '^', old, KIT)
            extract(commit, new, KIT)
            timing = {}
            with measure(timing, 'setup'):
                entries = inspect(binary, old / KIT, new / KIT, paths)
            pairs = [(1 << i, 1 << j) for i, j in combinations(range(len(paths)), 2)
                     if (paths[i], paths[j]) in history[commit]]
            for mask in range(1 << len(paths)):
                with measure(timing, 'query'):
                    missing, duplicates, fields = risk(entries, mask)
                    split = sum(bool(mask & a) != bool(mask & b) for a, b in pairs)
                output.writerow([commit, mask, missing, duplicates, fields, split, *timing['setup'],
                                 *timing['query']])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    with args.output.open('x', newline='') as stream:
        writer = csv.writer(stream, lineterminator='\n')
        writer.writerow(['commit', 'mask', 'missing', 'duplicates', 'fields', 'split', 'setup_wall',
                         'setup_cpu', 'query_wall', 'query_cpu'])
        collect(args.binary.resolve(), writer)
