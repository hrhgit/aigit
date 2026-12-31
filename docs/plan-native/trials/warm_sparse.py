"""Copy the build products, retaining incremental state for pending recompiles."""

from pathlib import Path
import re

from warm_inputs import affected, differences


def incremental_names(tree, dirty):
    names = set()
    for unit in dirty:
        if not unit['run']:
            directory = tree / Path(unit['marker']).parent.parent / 'out'
            depfile, = directory.glob('*.d')
            names.add(re.sub(r'-[0-9a-f]{16}$', '', depfile.stem))
    return names


def copy_unit(src, dst, clone_path):
    # Cargo 1.100 leaves extra compiler objects next to the finished rlib or
    # executable. Keep native build-script outputs, even when they end in .o.
    dst.mkdir()
    for path in src.iterdir():
        target = dst / path.name
        if path.name == 'out' and not (src / 'run').exists():
            target.mkdir()
            for item in path.iterdir():
                if not item.name.endswith('.rcgu.o'):
                    clone_path(item, target / item.name)
        else:
            clone_path(path, target)


def copy_build(src, dst, clone_path):
    dst.mkdir()
    for package in src.iterdir():
        dest = dst / package.name
        dest.mkdir()
        for unit in package.iterdir():
            copy_unit(unit, dest / unit.name, clone_path)


def sparse_clone(tree, work, cache, wanted, clone_path):
    dirty = affected(cache['units'], differences(cache['files'], wanted))
    prefixes = incremental_names(tree, dirty)
    work.mkdir()
    for folder in (Path('.'), Path('target'), Path('target/debug')):
        for src in (tree / folder).iterdir():
            relative = folder / src.name
            target = work / relative
            if str(relative) in ('target', 'target/debug'):
                target.mkdir()
            elif str(relative) == 'target/debug/build':
                copy_build(src, target, clone_path)
            elif str(relative) == 'target/debug/incremental':
                target.mkdir()
                for item in src.iterdir():
                    if item.name.split('-')[0] in prefixes:
                        clone_path(item, target / item.name)
            else:
                clone_path(src, target)
