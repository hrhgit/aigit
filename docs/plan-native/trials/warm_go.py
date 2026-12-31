"""Go 1.27 trial: let Go share package builds, select final executables by link ID."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from warm_inputs import digest
from warm_units import clock, elapsed, named, select


def run(source, cache, scratch, packages, *, export=False):
    graph = scratch / ('list.json' if export else 'build.json')
    mode = ['list', '-export'] if export else ['build', '-o', str(scratch / 'bin') + '/']
    env = dict(os.environ, GOCACHE=str(cache), GOBIN=str(scratch / 'install'),
               GOENV='off', GOFLAGS='', GOWORK='off', GOTOOLCHAIN='local', GOPROXY='off',
               GOTMPDIR=str(scratch), GOMODCACHE=os.environ['GOMODCACHE'])
    subprocess.run(['go', *mode, '-trimpath', '-buildvcs=false', '-mod=readonly',
                    '-debug-actiongraph', graph, *packages], cwd=source, env=env,
                   stdout=subprocess.DEVNULL, check=True)
    actions = json.loads(graph.read_text())
    graph.unlink()
    links = {a['Package']: a['ActionID'] for a in actions if a['Mode'] == 'link'}
    names = {Path(p).name for p in packages}
    if (len(names) != len(packages) or len(links) != len(packages)
            or {Path(p).name for p in links} != names or not all(links.values())):
        raise ValueError('expected distinct executable packages, one per argument')
    ran = {mode: [a['Package'] for a in actions if a['Mode'] == mode and a['Cmd']]
           for mode in ('build', 'link')}
    return links, ran


def build(root, source, save, packages, candidates=(), *, cache=None):
    start = clock()
    root = root.resolve()
    source = source.resolve()
    root.mkdir(exist_ok=True)
    cache = cache.resolve() if cache else root / '.cache'
    output = named(root, save)
    if output.exists() or source.is_relative_to(root) or root.is_relative_to(source):
        raise ValueError('use a fresh name and separate export and cache roots')
    if not Path(os.environ['GOMODCACHE']).is_absolute():
        raise ValueError('set GOMODCACHE to the private module cache')
    with tempfile.TemporaryDirectory(dir=root) as temp:
        scratch = Path(temp)
        (scratch / 'bin').mkdir()
        selected = None
        if candidates:
            # This can compile packages. Include that work in the comparison.
            links, ran = run(source, cache, scratch, packages, export=True)
            entries = {name: json.loads((named(root, name) / 'record.json').read_text())
                       for name in candidates}
            misses = {name: {key for key, value in links.items()
                             if record.get(key, {}).get('action') != value}
                      for name, record in entries.items()}
            # The output directory is new. Each hit, even in the first candidate,
            # must be materialized. Package archives stay in Go's own cache.
            selected = select(set(links), misses, resident=False)
            for name, hits in selected.donors.items():
                for key in hits:
                    filename = Path(key).name
                    path = root / name / 'bin' / filename
                    if not os.access(path, os.X_OK) or digest(path) != entries[name][key]['digest']:
                        raise ValueError(f'changed executable: {path}')
                    shutil.copy2(path, scratch / 'bin' / filename)
            if selected.rebuild:
                actual, additional = run(source, cache, scratch, packages)
                if links != actual:
                    raise ValueError('Go list and build disagree about link inputs')
                for mode in ran:
                    ran[mode].extend(additional[mode])
        else:
            links, ran = run(source, cache, scratch, packages)
        manifest = {key: dict(action=value, digest=digest(scratch / 'bin' / Path(key).name))
                    for key, value in links.items()}
        (scratch / 'record.json').write_text(json.dumps(manifest))
        scratch.rename(output)
    return dict(save=save, total=elapsed(start), selection=selected.summary() if selected else None,
                compiled=len(ran['build']), linked=len(ran['link']), actions=ran)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('source', type=Path)
    parser.add_argument('save')
    parser.add_argument('packages', nargs='+')
    parser.add_argument('--candidates', nargs='+', default=[])
    print(json.dumps(build(**vars(parser.parse_args()))))
