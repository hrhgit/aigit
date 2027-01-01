"""Size limit, cleaning order and damage in the store of .aigit/warm. Takes a second, needs no compiler.

Usage: python3 -B warm_store_check.py [directory on the filesystem to check]
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parents[3] / '.aigit'
sys.path.insert(0, str(SCRIPTS))

import warm  # noqa: E402
import warm_files  # noqa: E402
import warm_trim  # noqa: E402

MB = 1 << 20


def expect(condition, what):
    if not condition:
        raise AssertionError(what)


def missing(entry, record, output):
    try:
        warm.restore(entry, record, {'program': output})
    except warm.CACHE_ERRORS:
        expect(not output.exists(), 'left a partial output')
        return True
    return False


def check(root):
    subprocess.run(['git', 'init', '-q', root], check=True)
    os.environ.update(AIGIT_WARM_COMMON=str(root / '.git'), AIGIT_WARM_WORKSPACE=str(SCRIPTS.parent))
    store = warm.cache_root('')
    subprocess.run(['git', '-C', root, 'config', 'aigit-warm.maxSize', '10m'], check=True)
    source, output = root / 'source', root / 'output'

    def put(number):
        source.write_bytes(os.urandom(MB))
        source.chmod(0o755)
        entry = warm.cache_root('rust') / f'group{number % 3}' / f'{number:064d}'
        warm.publish(entry, {'program': source}, {})
        return entry

    saved = [put(number) for number in range(9)]
    expect(all(entry.is_dir() for entry in saved), 'cleaned below the limit')
    warm.used(saved[0])
    left, running = store / 'rust/group0/tmpold', store / 'rust/group0/tmpnew'
    left.mkdir(), running.mkdir()
    os.utime(left, (1, 1))
    record = json.loads((saved[1] / 'record.json').read_bytes())
    with (saved[1] / 'program').open('rb') as reader:
        put(9), put(10)
        expect(len(reader.read()) == MB, 'an open file was cut short')
    expect(saved[0].is_dir() and saved[8].is_dir(), 'cleaned something in use')
    expect(not saved[1].exists() and missing(saved[1], record, output), 'the oldest entry is still there')
    expect(not left.exists() and running.exists(), 'scratch directories')
    total = sum(f.stat().st_blocks * 512 for f in store.rglob('*') if f.is_file())
    expect(total < 10 * MB, 'over the limit')

    entry = saved[8]
    record = json.loads((entry / 'record.json').read_bytes())
    warm.restore(entry, record, {'program': output})
    expect(warm_files.digest(output) == record['digest'], 'different contents')
    expect(os.access(output, os.X_OK), 'lost permissions')
    with output.open('r+b') as stream:
        stream.write(b'changed here')
    expect(warm_files.digest(entry / 'program') == record['digest'], 'an edit reached the store')
    output.unlink()
    with (entry / 'program').open('r+b') as stream:
        stream.write(b'damaged')
    expect(missing(entry, record, output), 'damage not noticed')

    mixed = saved[0] / 'extra.txt'
    mixed.write_bytes(b'keep')
    with warm.turn(entry.parent):
        warm_trim.trim(store, 0)
        expect(entry.is_dir(), 'removed a group in use')
    expect(mixed.read_bytes() == b'keep', 'removed an unrecognized file')

    # The same size and time, so only a generation can tell.
    source.write_bytes(b'a' * 100)
    for byte in (b'b', b'c', b'd'):
        before, info = warm_files.generation(source), source.stat()
        with source.open('r+b') as stream:
            stream.write(byte)
        os.utime(source, ns=(info.st_atime_ns, info.st_mtime_ns))
        expect(not warm_files.same_contents(before, warm_files.generation(source)), 'missed an edit')

    for number in range(300):
        fake = store / f'rust/many{number % 60}/{number}'
        fake.mkdir(parents=True)
        (fake / 'CACHEDIR.TAG').write_text(warm_trim.TAG)
    start = time.monotonic()
    warm_trim.trim(store, 1 << 50)
    clones = warm_files.clone(source, root / 'clone')
    print(json.dumps(dict(ok=True, clones=clones, scan_300_ms=round((time.monotonic() - start) * 1000, 1))))


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(dir=sys.argv[1] if len(sys.argv) > 1 else None) as name:
        check(Path(name).resolve())
