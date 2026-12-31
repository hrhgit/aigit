"""Compose local Cargo 1.100 units in a private, fixed-path build tree."""

from pathlib import Path
import shutil

from warm_inputs import affected, differences, digest, target_stamp
from warm_units import select


def graph(cache):
    # Cargo fingerprints can be equal even with different file contents. Use
    # them only as edges within one record, never as a content cache key.
    units = cache['units']
    return {u['marker']: [units[d]['marker'] if d in units else d for d in u['deps']]
            for u in units.values()}


def plan_units(records, wanted):
    resident = next(iter(records.values()))
    edges = graph(resident)
    misses = {}
    for name, cache in records.items():
        if graph(cache) != edges:
            raise ValueError(f'different dependency graph: {name}')
        dirty = affected(cache['units'], differences(cache['files'], wanted))
        misses[name] = {unit['marker'] for unit in dirty}
    return select(set(edges), misses)


def folder(marker):
    path = Path(marker)
    if (len(path.parts) != 7 or path.parts[:3] != ('target', 'debug', 'build')
            or '..' in path.parts or path.parent.name not in ('fingerprint', 'run')
            or path.name != 'invoked.timestamp'):
        raise ValueError(f'unexpected Cargo unit path: {marker}')
    return path.parent.parent


def outputs(tree, marker):
    directory = tree / folder(marker)
    if Path(marker).parent.name == 'run':
        paths = [directory / 'run/stdout', *(directory / 'out').rglob('*')]
    else:
        paths = [p for p in (directory / 'out').iterdir()
                 if p.suffix != '.d' and not p.name.endswith('.rcgu.o')]
    return {str(p.relative_to(directory)): digest(p) for p in paths if p.is_file()}


def verify_edges(trees, records, sources, rebuild):
    """At each splice compare actual local dependency artifacts byte for byte."""
    checked = set()
    for marker, dependencies in graph(next(iter(records.values()))).items():
        if marker in rebuild:
            continue
        provider = sources[marker]
        for dep in dependencies:
            if dep not in sources or sources[dep] == provider:
                continue
            key = (provider, sources[dep], dep)
            if key in checked:
                continue
            left = outputs(trees[provider], dep)
            if not left or left != outputs(trees[sources[dep]], dep):
                raise ValueError(f'incompatible dependency output: {dep}')
            checked.add(key)


def compose(work, records, selection, wanted, clone):
    resident = next(iter(records))
    trees = {resident: work}
    providers = dict.fromkeys(graph(records[resident]), resident)
    for name, markers in selection.donors.items():
        tree = work.parent / name / 'tree'
        if target_stamp(tree / 'target')[1] != records[name]['stamp']:
            raise ValueError(f'changed donor: {name}')
        for generated, expected in records[name]['generated'].items():
            if digest(tree / generated) != expected:
                raise ValueError(f'changed generated input: {generated}')
        trees[name] = tree
        providers.update(dict.fromkeys(markers, name))
    verify_edges(trees, records, providers, selection.rebuild)

    # Restore the donor's actual source time only on a verified content match.
    # Force every remaining stale consumer to run even when sharing such a file.
    for name, markers in selection.donors.items():
        tree = trees[name]
        for unit in records[name]['units'].values():
            marker = unit['marker']
            if marker not in markers:
                continue
            path = folder(marker)
            shutil.rmtree(work / path)
            clone(tree / path, work / path)
            for fp in (work / path / 'fingerprint').glob('bin-*.json'):
                # Cargo also exports a copy to target/debug.
                exported = Path('target/debug') / fp.stem.removeprefix('bin-')
                (work / exported).unlink()
                clone(tree / exported, work / exported)
            for source in unit['inputs']:
                if source in wanted and records[resident]['files'].get(source) != wanted[source]:
                    if digest(tree / source) != wanted[source][1]:
                        raise ValueError(f'changed donor input: {source}')
                    shutil.copystat(tree / source, work / source)
    if selection.donors:
        for marker in selection.rebuild:
            fp, = (work / folder(marker) / 'fingerprint').glob('*.json')
            fp.with_suffix('').unlink()
