"""Store and retrieve verified sets of build outputs, shared by all work trees."""

from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from warm_files import clone, copy_metadata, digest, exchange, fetch, generation, same_contents
from warm_trim import TAG, account


def check_times(paths, started):
    for path in paths:
        if path.stat().st_ctime_ns > started:
            raise ValueError(f'input changed during compilation: {path}')


def input_sums(saved, paths, started, *, parallel=False):
    stamps = {path: generation(path) for path in paths}
    sums = {}
    for path, stamp in stamps.items():
        prior = saved.get(str(path))
        if prior and same_contents(prior[0], stamp):
            sums[path] = prior[1]
    pending = paths.difference(sums)
    trace(f'inputs read={len(pending)} unchanged={len(sums)}')
    if parallel and len(pending) > 1:
        from concurrent.futures import ThreadPoolExecutor
        ordered = sorted(pending, key=lambda path: -path.stat().st_size)
        with ThreadPoolExecutor(max_workers=2) as pool:
            sums.update(zip(ordered, pool.map(digest, ordered)))
    else:
        for path in pending:
            sums[path] = digest(path)
    check_times(paths, started)
    updates = {str(p): [stamps[p], sums[p]] for p in pending if stamps[p]}
    return sums, stamps, updates


def key(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def cache_root(language):
    # Inside the center's data directory, where aigit-disk looks for tagged
    # caches to clean. The shell entry and the small client use this path too.
    workspace = Path(__file__).resolve().parents[1]
    common = os.getenv('AIGIT_WARM_COMMON') if str(workspace) == os.getenv('AIGIT_WARM_WORKSPACE') else None
    if not common:
        common = subprocess.check_output(
            ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'],
            cwd=workspace, stderr=subprocess.DEVNULL, text=True).rstrip('\n')
    return Path(common) / 'aigit/warm/v1' / language


@contextmanager
def turn(identity, *, wait=True, inherited=None):
    # Keep the inode after release. Replacing it can split a waiting queue.
    identity.parent.mkdir(parents=True, exist_ok=True)
    file = identity.with_suffix('.lock')
    with file.open('ab') if inherited is None else os.fdopen(inherited, 'ab') as lock:
        if inherited is not None and not os.path.samestat(os.fstat(inherited), file.stat()):
            raise ValueError('inherited lock belongs to another key')
        start = time.monotonic_ns()
        waited = False
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if not wait:
                raise
            waited = True
            fcntl.flock(lock, fcntl.LOCK_EX)
            trace(f'wait_ns={time.monotonic_ns() - start}')
        yield waited


def copy_output(source, destination):
    start = time.monotonic_ns()
    result = fetch(source, destination)
    trace(f'copy_ns={time.monotonic_ns() - start}')
    return result


def remember(file, data):
    # Readers must see either the old index or the complete new one.
    file.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=file.parent) as name:
        pending = Path(name) / 'index'
        pending.write_text(json.dumps(data))
        pending.replace(file)


def update_blocks(output, compact, info):
    # Read at the filesystem's preferred transfer size. Only issue writes
    # for differing blocks. Verify every changed range against the compiler.
    block_size = info.st_blksize
    chunk = max(block_size, os.statvfs(output).f_bsize)
    checksum = hashlib.sha256()
    changed = 0
    with output.open('rb') as source, compact.open('r+b') as target:
        fd = target.fileno()
        # Size changes only affect this private clone. The last partial block
        # and any zero-filled extension participate in the same comparison.
        if os.fstat(fd).st_size != info.st_size:
            os.ftruncate(fd, info.st_size)
        offset = 0
        while data := source.read(chunk):
            checksum.update(data)
            before = os.pread(fd, len(data), offset)
            if before != data:
                for start in range(0, len(data), block_size):
                    block = data[start:start + block_size]
                    if before[start:start + block_size] != block:
                        if os.pwrite(fd, block, offset + start) != len(block):
                            raise OSError('short write while sharing unchanged blocks')
                        changed += len(block)
                if os.pread(fd, len(data), offset) != data:
                    raise ValueError('compiled output differs after sharing unchanged blocks')
            offset += len(data)
        if offset != info.st_size or os.fstat(fd).st_size != offset:
            raise ValueError('output changed size while sharing unchanged blocks')
    return changed, checksum.hexdigest()


def share_blocks(previous, output):
    # Only completed, private linker outputs qualify. Cargo may already be
    # using an rmeta when its archive finishes, so never replace a library.
    info = output.stat()
    if not previous.is_file() or not info.st_size:
        return
    with tempfile.TemporaryDirectory(dir=output.parent) as name:
        compact = Path(name) / 'compact'
        if not clone(previous, compact):
            return
        changed, checksum = update_blocks(output, compact, info)
        # Preserve the new output's permissions and timestamps, never the
        # previous ones.
        if not copy_metadata(output, compact):
            return
        stamp = generation(compact)
        compact.replace(output)
        trace(f'changed_bytes={changed} total_bytes={info.st_size}')
        return stamp, checksum


def share_output(root, output):
    # Some tools always emit a new file even on a hit. The caller still owns
    # this private output. Only its exact content can supply the disk blocks.
    if output.is_symlink() or output.stat().st_nlink != 1:
        return
    stamp = generation(output)
    checksum = digest(output)
    directory = root / checksum
    with turn(directory, wait=False):
        if directory.is_dir():
            with tempfile.TemporaryDirectory(dir=output.parent) as name:
                compact = Path(name) / 'compact'
                try:
                    record = json.loads((directory / 'record.json').read_bytes())
                    saved = record['generation']['data'] if record['digest']['data'] == checksum else None
                    verified_copy(directory / 'data', compact, checksum, saved)
                except CACHE_ERRORS as error:
                    trace(f'native output: {error}')
                else:
                    if not copy_metadata(output, compact):
                        return
                    stamp = generation(compact)
                    compact.replace(output)
                    trace(f'shared_bytes={output.stat().st_size}')
                    return [stamp, checksum]
        publish(directory, {'data': output}, {}, verified={'data': [stamp, checksum]})
        return [stamp, checksum]


def previous_entry(hint, parent):
    if hint.is_file():
        name = json.loads(hint.read_bytes())
        if len(name) == 64 and all(c in '0123456789abcdef' for c in name):
            return parent / name
    return None


def compact_outputs(hint, directory, files):
    # The hint chooses only a space-saving starting point. It need not be
    # current. It never decides whether a compiler is run or what bytes to use.
    verified = {}
    try:
        previous = previous_entry(hint, directory.parent)
        if previous:
            for label, file in files.items():
                verified[label] = share_blocks(previous / label, file)
    except CACHE_ERRORS as error:
        trace(f'block sharing: {error}')
    return verified


def publish(directory, files, record, hint=None, *, verified=None, lasting=True):
    # The per-key lock covers the whole read, build and publish sequence.
    # A failed verification can leave a damaged entry to replace.
    directory.parent.mkdir(parents=True, exist_ok=True)
    if hint:
        verified = compact_outputs(hint, directory, files)
    with tempfile.TemporaryDirectory(dir=directory.parent) as name:
        pending = Path(name)
        hashes = {}
        for label, path in files.items():
            cloned, checksum = copy_output(path, pending / label)
            prior = verified.get(label) if verified else None
            if cloned and prior and same_contents(prior[0], generation(path)):
                hashes[label] = prior[1]
            else:
                hashes[label] = checksum or digest(pending / label)
        if record is None:
            # A single program with no other data can be checked by the
            # small native client as well as by the Python worker.
            (pending / 'checksum').write_text(hashes['program'] + '\n')
        else:
            record['digest'] = hashes['program'] if files.keys() == {'program'} else hashes
            record['generation'] = {label: generation(pending / label) for label in files}
            (pending / 'record.json').write_text(json.dumps(record))
        if lasting:
            # Each entry can be dropped on its own. That is only a later miss.
            (pending / 'CACHEDIR.TAG').write_text(TAG)
        if directory.is_dir():
            # The old entry ends up in the scratch directory, so the usual
            # cleanup removes only this cache entry.
            if not exchange(pending, directory):
                raise OSError(f'cannot replace cache entry {directory}')
        else:
            pending.rename(directory)
    if hint:
        remember(hint, directory.name)
    if lasting:
        account(cache_root(''), directory, turn, remember)


def used(directory):
    # The age of the tag decides what gets cleaned first, both here and in
    # aigit-disk. Reading an entry does not change any other time.
    try:
        os.utime(directory / 'CACHEDIR.TAG')
    except FileNotFoundError:
        pass


def verified_copy(source, destination, expected, saved):
    # An unchanged generation after a clone proves that it still had the
    # published bytes then. Everything else is compared by contents.
    cloned, checksum = copy_output(source, destination)
    if cloned and same_contents(saved, generation(source)):
        return
    if (checksum or digest(destination)) != expected:
        raise ValueError(f'缓存中的编译文件已变化 {source}')


def restore(directory, record, files, prepare=None):
    # Prepare and check the whole set before changing any compiler output.
    used(directory)
    parent = Path(os.path.commonpath([path.parent for path in files.values()]))
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=parent) as name:
        pending = Path(name)
        hashes = record['digest']
        if files.keys() == {'program'}:
            hashes = {'program': hashes}
        saved = record.get('generation', {})
        for label in files:
            verified_copy(directory / label, pending / label, hashes[label], saved.get(label))
        if 'program' in files and not os.access(pending / 'program', os.X_OK):
            raise ValueError(f'缓存中的程序不可执行 {directory}')
        # clonefile preserves the donor's mtime. Cargo compares each new
        # output with its local build script and dependencies on the next run.
        for label in files:
            os.utime(pending / label, None)
        if prepare:
            prepare(pending, record)
        for label, path in files.items():
            if path.parent != parent:
                path.parent.mkdir(parents=True, exist_ok=True)
            (pending / label).replace(path)
        # Only unmodified, privately verified copies can supply an input
        # digest to another compiler. A rename can move ctime, so look last.
        return {str(path): [generation(path), hashes[label]]
                for label, path in files.items()} if not prepare else {}


CACHE_ERRORS = (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError,
                subprocess.CalledProcessError)


def trace(message):
    if os.getenv('AIGIT_WARM_TRACE') == '1':
        print(f'aigit warm: {message}', file=sys.stderr)
