"""Compare preparing identical fixtures per case and once per revision pair."""
import argparse
import io
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory

from posterior import emit, git, measure, report_cost
from route_rust import NEW, SUITE, git_files
from route_sources import read_pair, write_files
from route_collect import KIT, batches
from route_expand import extra_paths
from route_speed import INPUTS, prepare, read_sources


def archive(revision, paths):
    data = git('archive', '--format=tar', revision, '--', *paths)
    with tarfile.open(fileobj=io.BytesIO(data)) as stream:
        return {item.name: stream.extractfile(item).read() for item in stream if item.isfile()}


def contents(folder):
    return {path.relative_to(folder): (path.read_bytes(), path.stat().st_mode & 0o111)
            for path in folder.rglob('*') if path.is_file()}


def go(program, order, groups):
    costs = {name: [] for name in order}
    for commit, paths, count in groups:
        reference = None
        for name in order:
            times = {}
            with measure(times, 'load'):
                sources = None
                if name == 'shared':
                    sources = read_sources(program, commit)
                elif name == 'batch':
                    sources = archive(commit + '^', [KIT]), archive(commit, INPUTS)
            costs[name].append(times)
            for _ in range(count):
                with TemporaryDirectory() as tmp:
                    folder = Path(tmp)
                    times = {}
                    with measure(times, 'prepare'):
                        _, _, versions = prepare(folder, commit, paths, sources=sources)
                    costs[name].append(times)
                    actual = contents(folder), versions
                    if reference is None:
                        reference = actual
                    if actual != reference:
                        raise ValueError((name, commit))
    return costs


def rust(program, order, old, paths):
    # The missing-method stage keeps the new tests while reverting the source.
    implementation = [path for path in paths if path != SUITE]
    switches = [(old, paths), (NEW, paths)] * 2 + [(old, implementation), (NEW, paths)]
    costs = {name: [] for name in order}
    reference = {}
    for name in order:
        times = {}
        with measure(times, 'load'):
            revisions = None
            if name == 'shared':
                before, after = read_pair(program, NEW, paths, paths)
                revisions = {old: before, NEW: after}
            elif name == 'batch':
                revisions = {old: git_files(old, paths), NEW: git_files(NEW, paths)}
        costs[name].append(times)
        with TemporaryDirectory() as tmp:
            folder = Path(tmp)
            for i, (revision, selected) in enumerate(switches):
                times = {}
                with measure(times, 'prepare'):
                    files = git_files(revision, selected) if revisions is None else revisions[revision]
                    write_files(folder, files, selected)
                costs[name].append(times)
                actual = contents(folder)
                if reference.setdefault(i, actual) != actual:
                    raise ValueError((name, revision, i))
    return costs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('program', type=Path)
    program = parser.parse_args().program
    groups = [(commit, paths + [p for p, _ in extra_paths(commit)], len(paths))
              for commit, paths in batches()]
    old = git('rev-parse', NEW + '^').decode().strip()
    paths = git('diff', '--name-only', '--no-renames', old, NEW).decode().splitlines()
    order = ['each', 'batch', 'shared']
    for trial in (1, 2):
        for language, costs in [('go', go(program, order, groups)),
                                ('rust', rust(program, order, old, paths))]:
            for name, rows in costs.items():
                emit(language=language, trial=trial, method=name,
                     load=report_cost(rows, 'load'), prepare=report_cost(rows, 'prepare'))
        order.reverse()


if __name__ == '__main__':
    main()
