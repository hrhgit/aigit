"""Correctness of .aigit/warm on a disk that can only copy (see docs/plus/test-warm.md).

Usage: warm_linux_check.py ROOT [step...], where ROOT/src is a disposable clone
of this repository and ROOT/other a second work tree of it. Never point it at a
clone in use: it empties both target directories and that clone's own store.
"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

TEST = ['cargo', 'test', '--locked', '--offline', '-p', 'aigit-disk', '--test', 'all',
        'version::plugin_version_text_and_json_match_spec']
GOOD = b'assert_eq!(name, "aigit-disk");'
BAD = b'assert_eq!(name, "aigit-DISK");'


def start(tree, *command):
    env = dict(os.environ, AIGIT_WARM_TRACE='1', CARGO_TERM_COLOR='never')
    return subprocess.Popen(['sh', '.aigit/warm', *(command or TEST)], cwd=tree, env=env,
                            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def finish(label, child, status=0):
    began = time.monotonic()
    text, _ = child.communicate()
    seen = {name: len(re.findall(f'aigit warm: {pattern}', text))
            for name, pattern in [('hit', 'Rust hit'), ('saved', 'Rust saved'), ('damaged', 'Rust restore')]}
    print(json.dumps(dict(step=label, status=child.returncode, wall=round(time.monotonic() - began, 2), **seen)),
          flush=True)
    if child.returncode != status:
        raise SystemExit(text[-3000:])
    if 'test result' not in text:
        raise SystemExit('no test was run')
    return seen, text


def expect(condition, what):
    if not condition:
        raise SystemExit(f'unexpected: {what}')


def swap(tree, old, new, *, hidden=False):
    file = tree / 'aigit-plus/aigit-disk/tests/version.rs'
    before, data = file.stat(), file.read_bytes()
    expect(data.count(old) == 1, 'assertion to change')
    file.write_bytes(data.replace(old, new))
    if hidden:
        # Same length and same time. Only the contents tell the two apart.
        os.utime(file, ns=(before.st_atime_ns, before.st_mtime_ns))


def empty(tree):
    shutil.rmtree(tree / 'target', ignore_errors=True)


def race(src, other, store):
    # Both trees start from nothing. Every unit is compiled once in total.
    shutil.rmtree(store, ignore_errors=True)
    empty(src), empty(other)
    first, second = start(src), start(other)
    (a, one), (b, two) = finish('race src', first), finish('race other', second)
    names = re.findall(r'Rust saved (\S+-[0-9a-f]{16})', one + two)
    expect(len(names) == len(set(names)), 'a unit compiled twice')
    expect(a['hit'] + a['saved'] == b['hit'] + b['saved'], 'units outside the cache')


def reuse(src, other, store):
    empty(other)
    seen, _ = finish('second tree', start(other))
    expect(seen['saved'] == 0 and seen['hit'] > 0, 'compiled again')
    for file in (other / 'target/debug/build').glob('*/*/out/*'):
        if file.suffix in ('', '.rlib', '.rmeta', '.so') and file.is_file():
            expect(os.fsencode(src) not in file.read_bytes(), f'path of the first tree in {file}')
    # Nothing may refer to the tree that compiled these files. Its .git also
    # holds the store and the second tree's own data, so keep that in place.
    hidden = src.with_name('hidden')
    hidden.mkdir()
    for name in ('target', 'aigit-plus', 'crates'):
        (src / name).rename(hidden / name)
    try:
        finish('without the first tree', start(other))
    finally:
        for item in list(hidden.iterdir()):
            item.rename(src / item.name)
        hidden.rmdir()


def broken(src, other, store):
    # Cargo itself goes by the time. With an empty target it asks the cache.
    swap(other, GOOD, BAD, hidden=True)
    try:
        empty(other)
        seen, _ = finish('broken assertion', start(other), 101)
        expect(seen['saved'] == 1, 'compiled more than the test')
        finish('first tree unaffected', start(src))
    finally:
        swap(other, BAD, GOOD, hidden=True)
    empty(other)
    seen, _ = finish('assertion restored', start(other))
    expect(seen['saved'] == 0, 'compiled again')


def damaged(src, other, store):
    changed = 0
    for file in store.glob('rust/*/*/*'):
        if file.name in ('program', 'rlib', 'library') and file.stat().st_size:
            before = file.stat()
            with file.open('r+b') as stream:
                stream.seek(before.st_size // 2)
                byte = stream.read(1)[0]
                stream.seek(-1, os.SEEK_CUR)
                stream.write(bytes([byte ^ 1]))
            os.utime(file, ns=(before.st_atime_ns, before.st_mtime_ns))
            changed += 1
    empty(other)
    seen, _ = finish(f'{changed} damaged entries', start(other))
    # Looked at once before and once after taking the writer's turn.
    expect(seen['damaged'] >= seen['saved'] > 0 and seen['hit'] == 0, 'damage not noticed')
    empty(other)
    seen, _ = finish('after repair', start(other))
    expect(seen['damaged'] == seen['saved'] == 0, 'repair incomplete')


def unavailable(src, other, store):
    # No room or no permission for the store: compile as without it.
    kept = store.with_name('kept')
    store.rename(kept)
    store.write_text('not a directory')
    swap(other, GOOD, BAD)
    try:
        finish('no store', start(other), 101)
        expect(store.is_file(), 'made a store')
    finally:
        swap(other, BAD, GOOD)
        store.unlink()
        kept.rename(store)


def main(root, *names):
    src, other = root / 'src', root / 'other'
    store = src / '.git/aigit-build-cache/v1'
    steps = [race, reuse, broken, damaged, unavailable]
    for step in steps:
        if not names or step.__name__ in names:
            step(src, other, store)


if __name__ == '__main__':
    main(Path(sys.argv[1]).resolve(), *sys.argv[2:])
