#!/usr/bin/env python3
"""Reproduce three false passes with a workspace snapshot made by warm_copy.py."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from warm_copy import build
from warm_inputs import differences, digest, sources


def run_test(root, saved, artifacts, package, target, case, expect_failure):
    tree = root / saved / 'tree'
    item, = [a for a in artifacts if a['profile']['test'] and a['target']['name'] == target
             and Path(a['manifest_path']).parent.name == package]
    binary = tree / Path(item['executable']).relative_to(root / 'work')
    manifest = tree / Path(item['manifest_path']).parent.relative_to(root / 'work')
    env = dict(os.environ, CARGO_MANIFEST_DIR=str(manifest))
    env['CARGO_BIN_EXE_aigit-disk'] = str(tree / 'target/debug/aigit-disk')
    command = [binary, case, '--exact']
    names = subprocess.check_output([*command, '--list', '--format', 'terse'],
                                    cwd=manifest, env=env, text=True)
    if names.splitlines() != [f'{case}: test']:
        raise AssertionError(f'{case}: unexpected test filter result')
    result = subprocess.run(command, cwd=manifest, env=env)
    if result.returncode != (101 if expect_failure else 0):
        raise AssertionError(f'{case}: unexpected result')
    if item['fresh'] == (package == 'aigit-store'):
        raise AssertionError(f'{case}: unexpected reuse of test binary')


def check(root, clean, scratch, label, path, edit, *test, per_unit=False):
    broken = scratch / label
    shutil.copytree(clean, broken)
    file = broken / path
    previous = file.stat()
    file.write_text(edit(file.read_text()))
    os.utime(file, ns=(previous.st_atime_ns, previous.st_mtime_ns))
    bad = label + '-broken'
    good = label + '-restored'
    plan, _, artifacts = build(root, broken, bad, candidates=['main'], per_unit=per_unit)
    if plan['selected'] != 'main':
        raise AssertionError('the workspace donor must be reusable')
    run_test(root, bad, artifacts, *test, expect_failure=True)
    plan, _, artifacts = build(root, clean, good, own=bad, candidates=[])
    if plan['selected'] != bad:
        raise AssertionError('must restore using the broken cache')
    run_test(root, good, artifacts, *test, expect_failure=False)


def break_version(text):
    return text.replace('fn main() {', '''fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("PROBE_WARM_COPY");
        return;
    }''', 1)


def embedded_bytes(root, clean, scratch, *, per_unit=False):
    path = Path('aigit-plus/aigit-agent/hosts/agy/plugin.json')
    changed = scratch / 'bytes'
    shutil.copytree(clean, changed)
    data = (clean / path).read_bytes()
    edited = data.replace(b'Antigravity', b'ANTIgravity')
    if data == edited or len(edited) != len(data):
        raise AssertionError('expected equal-length change to embedded template')
    (changed / path).write_bytes(edited)
    shutil.copystat(clean / path, changed / path)
    plan, _, _ = build(root, changed, 'bytes-edited', candidates=['main'], per_unit=per_unit)
    if plan['selected'] != 'main':
        raise AssertionError('expected an actual copy')
    binary = 'tree/target/debug/aigit-agent-agy'
    if data not in (root / 'main' / binary).read_bytes():
        raise AssertionError('missing original template')
    if edited not in (root / 'bytes-edited' / binary).read_bytes():
        raise AssertionError('missing updated template')


def compare_clean(root, clean, task):
    """Compare every workspace executable after two copies and a clean build."""
    build(root, clean, 'main', candidates=[])
    programs = {}
    for label, candidates in [('copy', ['main']), ('chain', ['copy']), ('cold', [])]:
        plan, result, artifacts = build(root, task, label, candidates=candidates)
        if plan['selected'] != next(iter(candidates), None):
            raise AssertionError(f'{label}: expected a different starting point')
        if label == 'chain' and any(not item['fresh'] for item in artifacts):
            raise AssertionError('unchanged second copy triggered a rebuild')
        if label == 'cold' and any(item['fresh'] for item in artifacts):
            raise AssertionError('expected a clean build')
        tree = root / label / 'tree'
        outputs = {}
        for item in artifacts:
            if item['executable']:
                path = Path(item['executable']).relative_to(root / 'work')
                outputs[path] = digest(tree / path)
        if len(outputs) <= result['counts']['tests']:
            raise AssertionError('missing workspace programs')
        programs[label] = outputs
        print(f"{label}: {len(outputs)} executables including {result['counts']['tests']} tests",
              flush=True)
    for label in ('copy', 'chain'):
        changed = differences(programs[label], programs['cold'])
        if changed:
            raise AssertionError(f'{label}: executables differing from clean build: {sorted(changed)}')
    print('Both copies match a clean build.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path, help='cache root with main, or an empty root for --compare-clean')
    parser.add_argument('source', type=Path, help='original clean export')
    parser.add_argument('--compare-clean', type=Path, metavar='TASK',
                        help='compare workspace executables for a task export against a cold build')
    parser.add_argument('--per-unit', action='store_true', help='run false-pass probes on sparse copies')
    args = parser.parse_args()
    root = args.root.resolve()
    clean = args.source.resolve()
    if args.compare_clean:
        compare_clean(root, clean, args.compare_clean.resolve())
        return
    if sources(clean) != sources(root / 'main/tree', built=True):
        raise ValueError('source must match the prepared main cache')
    with tempfile.TemporaryDirectory(dir=root.parent) as folder:
        scratch = Path(folder)
        check(root, clean, scratch, 'doc', 'docs/plugins/environment.md',
              lambda text: text.replace('GIT_PREFIX', 'PROBE_WARM_COPY'),
              'aigit-plugin-kit', 'aigit_plugin_kit',
              'git::tests::env_cleanup_lists_match_documented_single_source',
              per_unit=args.per_unit)
        check(root, clean, scratch, 'version', 'aigit-plus/aigit-disk/src/main.rs',
              break_version, 'aigit-disk', 'all', 'version::plugin_version_text_and_json_match_spec',
              per_unit=args.per_unit)
        check(root, clean, scratch, 'golden', 'formal/store-golden.json',
              lambda _: 'PROBE_WARM_COPY', 'aigit-store', 'store_golden', 'journal_traces_match_lean',
              per_unit=args.per_unit)
        embedded_bytes(root, clean, scratch, per_unit=args.per_unit)


if __name__ == '__main__':
    main()
