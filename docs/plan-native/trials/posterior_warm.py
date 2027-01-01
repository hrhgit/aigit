"""Measure post-merge observations against a separately executed interface probe."""

import argparse
import ast
from collections import Counter
from functools import cache
import inspect
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

from minimum_impact import check_calls, compile_packet, sources
from posterior import (MAC, SHARED, choices, clean_env, emit, extract, history, measure,
                       merge, report_cost)
from posterior_search import split_after_failure

TRIALS = Path('docs/plan-native/trials')


@cache
def definitions(source):
    """Facts for plain top-level Python definitions and explicit imports."""
    tree = ast.parse(source)
    names = {}
    for node in tree.body:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
            names[node.name] = node
        elif isinstance(node, (ast.ImportFrom, ast.Import)):
            for alias in node.names:
                names[alias.asname or alias.name] = node
        elif isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    names[target.id] = node
    return tree, names


def incompatible(fn, call, *, method=False):
    # Leave decorators, variable arity and unpacking to the real run.
    args = fn.args
    if (fn.decorator_list or args.vararg or args.kwarg or args.posonlyargs
            or any(isinstance(n, ast.Starred) for n in call.args)
            or any(k.arg is None for k in call.keywords)):
        return False
    params = inspect.Parameter
    required = len(args.args) - len(args.defaults)
    positional = [
        params(arg.arg, params.POSITIONAL_OR_KEYWORD, default=params.empty if i < required else None)
        for i, arg in enumerate(args.args)]
    keywords = [params(arg.arg, params.KEYWORD_ONLY, default=params.empty if value is None else None)
                for arg, value in zip(args.kwonlyargs, args.kw_defaults, strict=True)]
    signature = inspect.Signature(positional + keywords)
    try:
        signature.bind(*([None] * (len(call.args) + method)), **{k.arg: None for k in call.keywords})
    except TypeError:
        return True
    return False


def hints(files, changed):
    # These are rankings. A module may export names dynamically and a Python
    # variable may have a different type even when its name matches a class.
    reasons = set()
    for name in changed:
        if not name.endswith('.py'):
            continue
        tree, _ = definitions(files[name])
        imported = {}
        for node in tree.body:
            if not isinstance(node, ast.ImportFrom) or node.level or node.module + '.py' not in files:
                continue
            _, available = definitions(files[node.module + '.py'])
            for alias in node.names:
                if alias.name not in available:
                    reasons.add((name, 'import', alias.name))
                imported[alias.asname or alias.name] = available.get(alias.name)
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            fn = node.func
            if isinstance(fn, ast.Name):
                target = imported.get(fn.id)
                if isinstance(target, ast.FunctionDef) and incompatible(target, node):
                    reasons.add((name, 'function', fn.id))
            elif isinstance(fn, ast.Attribute) and isinstance(fn.value, ast.Name):
                for key, cls in imported.items():
                    if key.lower() != fn.value.id or not isinstance(cls, ast.ClassDef):
                        continue
                    for method in cls.body:
                        if (isinstance(method, ast.FunctionDef) and method.name == fn.attr
                                and incompatible(method, node, method=True)):
                            reasons.add((name, 'method', key + '.' + fn.attr))
    return sorted(reasons)


def record_shape(root):
    # Derive the reference from the actual shared build. Ignore volatile
    # values but detect missing records or a broken embedded JSON stream.
    def objects(value):
        if not isinstance(value, str) or not value:
            return False
        try:
            return all(isinstance(json.loads(line), dict) for line in value.splitlines())
        except ValueError:
            return False

    records = []
    for path in (root / '.git').rglob('record.json'):
        fields = json.loads(path.read_bytes())
        records.append(sorted((k, objects(v)) for k, v in fields.items()))
    return sorted(records)


def build(root, setup):
    with patch.dict(os.environ, clean_env(), clear=True):
        root.mkdir()
        setup(root)
        command = ['sh', '.aigit/warm', 'cargo', 'build', '--offline', '-p', 'probe']
        result = subprocess.run(command, cwd=root, capture_output=True)
        if result.returncode:
            return False, None
        ran = subprocess.run([root / 'target/debug/probe'], cwd=root, capture_output=True)
        return (ran.returncode == 0 and ran.stdout == b'42\n'), record_shape(root)


def materialize(tools, paths, files):
    for name in paths:
        if name in files:
            (tools / name).write_bytes(files[name])
        else:
            (tools / name).unlink(missing_ok=True)


def reference(tools, packet, root):
    # The answer key from the earlier study. The predictor has no access to
    # the packet, the four implicated paths, or their expected relationship.
    sys.path.insert(0, str(tools))
    try:
        for module in tools.glob('*.py'):
            sys.modules.pop(module.stem, None)
        return check_calls(*packet, root)
    except (ImportError, TypeError):
        return False
    finally:
        sys.path.pop(0)


def adaptive(root, setup, paths, old, merged, weights, guided):
    tools = root / '.aigit'
    work = root / 'work'
    rows = []

    def observe(mask):
        files = old | {name: merged[name] for name in choices(paths, mask)}
        materialize(tools, paths, files)
        row = dict(mask=mask)
        with measure(row, 'build_ms'):
            passed, shape = build(work, setup)
            shutil.rmtree(work)
        rows.append(row)
        return shape if passed else None

    baseline = observe(0)
    assert baseline, 'shared baseline failed'
    bits = {1 << i: weights[path] for i, path in enumerate(paths)}
    full = sum(bits)

    @cache
    def check(mask):
        return mask == 0 or observe(mask) == baseline

    if guided and not check(full):
        # Only inspect the failed candidate, with the old version as control.
        # Suspect callers can be innocent. This is a proposal, not a proof.
        existing = set(hints(old, set(paths) & old.keys()))
        failed = old | {name: merged[name] for name in paths}
        suspect = {name for name, _, _ in set(hints(failed, paths)) - existing}
        bits = {1 << i: weights[p] for i, p in enumerate(paths) if p not in suspect}
    picked = split_after_failure(bits, check)
    emit(guided=guided, picked=picked, kept=sorted(choices(paths, picked)),
         reference_build=rows[0]['build_ms'], tested=[r['mask'] for r in rows[1:]],
         builds=report_cost(rows[1:], 'build_ms'))


def run(root, mode):
    times = {}
    with measure(times, 'prep'):
        tree, conflicts = merge()
        edits = Counter(p for paths in history().values() for p in paths)
        old, merged = sources(SHARED), sources(tree)
        paths = sorted(p for p in merged if '.aigit/' + p not in conflicts
                       and merged[p] != old.get(p))
        weights = {p: edits['.aigit/' + p] for p in paths}
        assert all(weights.values())
        extract(SHARED, root, '.aigit', str(TRIALS / 'warm_store_check.py'))
        extract(MAC, root, str(TRIALS / 'warm_cleanup_check.py'))
        setup = runpy.run_path(str(root / TRIALS / 'warm_cleanup_check.py'))['setup']
    if mode in ('split', 'guided'):
        emit(tree=tree, paths=paths, weights=weights, conflicts=sorted(conflicts), **times)
        return adaptive(root, setup, paths, old, merged, weights, mode == 'guided')
    masks = range(1 << len(paths))
    selected = [choices(paths, m) for m in masks]
    variants = [old | {p: merged[p] for p in keep} for keep in selected]
    if mode != 'ordered':
        with measure(times, 'static'):
            # Do not blame pre-existing findings (such as a conditional import)
            # on the change. Inspect unchanged callers in the candidate set too.
            existing = set(hints(old, set(paths) & old.keys()))
            risks = [sorted(set(hints(files, set(paths) & files.keys())) - existing)
                     for files in variants]
    emit(tree=tree, paths=paths, weights=weights, conflicts=sorted(conflicts),
         direct_edits=sum(edits[p] for p in conflicts), total_edits=edits.total(), **times)
    rows = []
    work = root / 'work'
    tools = root / '.aigit'
    priority = sorted(masks, key=lambda m: (-sum(weights[p] for p in selected[m]), m))
    order = masks if mode == 'audit' else [0] + [m for m in priority if m]
    for mask in order:
        if mode == 'screen' and risks[mask]:
            continue
        files = variants[mask]
        row = dict(mask=mask)
        if mode == 'audit':
            row['hints'] = risks[mask]
        materialize(tools, paths, files)
        if mode == 'audit':
            with measure(row, 'store_ms'):
                proc = subprocess.run([sys.executable, '-B', root / TRIALS / 'warm_store_check.py', root],
                                      env=clean_env(), capture_output=True, cwd=root)
                row['store'] = proc.returncode == 0 and json.loads(proc.stdout)['ok']
        with measure(row, 'build_ms'):
            passed, shape = build(work, setup)
            shutil.rmtree(work)
        if mask == 0:
            assert passed and shape and row.get('store', True), 'shared baseline failed'
            baseline = shape
        row.update(ran=passed, records=len(shape or []), same=passed and shape == baseline)
        rows.append(row)
        if mode != 'audit' and mask and row['same']:
            break
    if mode != 'audit':
        picked = rows[-1]['mask'] if rows[-1]['same'] else 0
        emit(mode=mode, picked=picked, kept=sorted(selected[picked]), reference_build=rows[0]['build_ms'],
             tested=[r['mask'] for r in rows[1:]], builds=report_cost(rows[1:], 'build_ms'))
        return tree, conflicts, {'.aigit/' + path for path in paths if path not in selected[picked]}

    audit(root, paths, tools, rows, variants, priority)


def audit(root, paths, tools, rows, variants, priority):
    # Only after collecting every prediction, execute the independent checks.
    times = {}
    with measure(times, 'reference'):
        (root / 'probe.rs').write_text('fn main() { let unused = 1; println!("rust-ok"); }\n')
        packets = {s: compile_packet(root, s) for s in dict.fromkeys(
            f['warm_client.rs'] for f in variants)}
        for row, files in zip(rows, variants, strict=True):
            materialize(tools, paths, files)
            row['valid'] = reference(tools, packets[files['warm_client.rs']], root)
            emit(**row)
    truth = {r['mask'] for r in rows if r['valid']}
    signals = dict(store=lambda r: r['store'], signature=lambda r: not r['hints'],
                   build=lambda r: r['ran'], compare=lambda r: r['same'],
                   combined=lambda r: not r['hints'] and r['same'])
    for stage, check in signals.items():
        allowed = {r['mask'] for r in rows if check(r)}
        emit(stage=stage, admitted=len(allowed), missed=sorted(allowed - truth),
             blocked=sorted(truth - allowed))
    first = next(i for i, m in enumerate(priority) if m in truth)
    prefix = priority[:first + 1]
    emit(valid=sorted(truth), all_cost=report_cost(rows, 'build_ms'),
         old_check=report_cost(rows, 'store_ms'), reference_ms=times['reference'],
         prefix=prefix, ordered=report_cost([rows[m] for m in prefix], 'build_ms'),
         screened=report_cost([rows[m] for m in prefix if not rows[m]['hints']], 'build_ms'))


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    sys.dont_write_bytecode = True
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--mode', choices=['audit', 'ordered', 'screen', 'split', 'guided'], default='audit')
    args = parser.parse_args()
    total = {}
    with measure(total, 'total_ms'), TemporaryDirectory(dir='/tmp') as folder:
        run(Path(folder).resolve(), args.mode)
    emit(**total)
