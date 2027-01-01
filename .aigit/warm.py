"""Store and retrieve verified sets of build outputs on macOS."""

from contextlib import contextmanager, nullcontext
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def check_times(paths, started):
    for path in paths:
        if path.stat().st_ctime_ns > started:
            raise ValueError(f'input changed during compilation: {path}')


# Darwin getattrlist(2): returned attributes, device, creation time, data
# generation, file ID. Attributes are packed on four-byte boundaries.
_ATTRS = 0x80000000 | 0x02 | 0x200 | 0x80000 | 0x02000000
_REQUEST = struct.pack('=HHIIIII', 5, 0, _ATTRS, 0, 0, 0, 0)
_REPLY = struct.Struct('=II16xIqqIQ')
_SYSTEM = ctypes.CDLL(None)


def generation(path):
    # GEN_COUNT is meaningful only on the same file. Zero (e.g. writable
    # mappings) and unavailable fields both require reading the contents.
    data = ctypes.create_string_buffer(_REPLY.size)
    if _SYSTEM.getattrlist(os.fsencode(path), _REQUEST, data, len(data), 0x20):
        return None
    size, mask, device, born, born_ns, count, file = _REPLY.unpack_from(data)
    if size != _REPLY.size or mask != _ATTRS or count == 0:
        return None
    return [device, file, born, born_ns, count]


def same_contents(before, after):
    # Creating a hard link changes ctime without modifying the data. Require
    # the same device, file number, birth time and nonzero content generation.
    return bool(after and before == after)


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
    workspace = Path(__file__).resolve().parents[1]
    common = os.getenv('AIGIT_WARM_COMMON') if str(workspace) == os.getenv('AIGIT_WARM_WORKSPACE') else None
    if not common:
        common = subprocess.check_output(
            ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'],
            cwd=workspace, stderr=subprocess.DEVNULL, text=True).rstrip('\n')
    return Path(common) / 'aigit-build-cache' / 'v1' / language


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


@contextmanager
def read_turn(identity):
    # Let the cleaner see ordinary readers. If a writer is building another
    # revision, try the immutable clone under the usual digest checks anyway.
    # In a batch, blocking here could prevent that same writer from finishing.
    with identity.with_suffix('.lock').open('rb') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            pass
        yield


def copy_output(source, destination):
    # clonefile preserves permissions and gives each caller independent writes.
    start = time.monotonic_ns()
    cloned = _SYSTEM.clonefile(os.fsencode(source), os.fsencode(destination), 0) == 0
    if not cloned:
        shutil.copy2(source, destination)
    trace(f'copy_ns={time.monotonic_ns() - start}')
    return cloned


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
        if _SYSTEM.clonefile(os.fsencode(previous), os.fsencode(compact), 0):
            return
        changed, checksum = update_blocks(output, compact, info)
        # copyfile.h: COPYFILE_METADATA = ACL | STAT | XATTR. Preserve the
        # new output's permissions and timestamps, never the previous ones.
        if _SYSTEM.copyfile(os.fsencode(output), os.fsencode(compact), None, 7):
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
                    if _SYSTEM.copyfile(os.fsencode(output), os.fsencode(compact), None, 7):
                        return
                    stamp = generation(compact)
                    compact.replace(output)
                    trace(f'shared_bytes={output.stat().st_size}')
                    record_hit(directory, {'data', 'record.json'}, 'self')
                    return [stamp, checksum]
        # This is block sharing after compilation. No tool invocation is saved.
        publish(directory, {'data': output}, {}, verified={'data': [stamp, checksum]},
                lock='self', cost_ns=0)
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


TAG = 'CACHEDIR.TAG'
SIGNATURE = b'Signature: 8a477f597d28d172789f06886806bc55\n'


def marker(lock, cost_ns, hits):
    # The two Go fast paths update the final integer under the same file lock.
    data = dict(version=1, cost_ns=cost_ns, lock=lock, hits=hits)
    return SIGNATURE + json.dumps(data, separators=(',', ':')).encode() + b'\n'


def admission(directory, files, sizes, *, cost_ns=None):
    from warm_budget import reserve
    # A marker or a block-sharing copy cannot save a future compilation.
    return reserve(directory, files, sizes, reclaim=bool(cost_ns))


def tag_verified_entry(directory, fd, names, lock):
    # Directories made before per-entry cleanup have no measured cost. Only
    # adopt the exact set of files we just verified. Unknown contents stay put.
    if set(os.listdir(fd)) != names:
        return
    for name in names:
        info = os.stat(name, dir_fd=fd, follow_symlinks=False)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            return
    data = marker(lock, None, 1)
    with admission(directory, {}, [len(data)]):
        flags = os.O_CREAT | os.O_EXCL | os.O_WRONLY
        with os.fdopen(os.open(TAG, flags, 0o644, dir_fd=fd), 'wb') as output:
            output.write(data)


def record_hit(directory, names, lock, observed=None):
    # Hits are evidence for retention, never an input to the compiler. Use
    # the directory handle so a repair cannot redirect a late update to the
    # next generation. A damaged or unavailable marker cannot undo a hit.
    try:
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            if observed is not None and not os.path.samestat(observed, os.fstat(fd)):
                return
            flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
            try:
                tag = os.open(TAG, flags, dir_fd=fd)
            except FileNotFoundError:
                tag_verified_entry(directory, fd, names, lock)
                return
            with os.fdopen(tag, 'r+b') as stream:
                info = os.fstat(tag)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    return
                fcntl.flock(tag, fcntl.LOCK_EX)
                old = stream.read()
                if not old.startswith(SIGNATURE):
                    return
                data = json.loads(old[len(SIGNATURE):])
                hits, cost = data['hits'], data['cost_ns']
                if (type(hits) is int and 0 <= hits < 2**64 - 1 and
                        marker(lock, cost, hits) == old):
                    os.pwrite(tag, marker(lock, cost, hits + 1), 0)
        finally:
            os.close(fd)
    except CACHE_ERRORS as error:
        trace(f'cache hit accounting: {error}')


def metadata_size(files, record):
    if record is None:
        return 65  # checksum plus newline
    # Sizes before the clone: five integers of at most 20 characters each
    # per file generation, and one 64-character digest per output.
    generations = {label: [2**64 - 1] * 5 for label in files}
    hashes = {label: '0' * 64 for label in files}
    value = hashes['program'] if files.keys() == {'program'} else hashes
    return len(json.dumps(dict(record, digest=value, generation=generations)))


def check_replacement(directory, pending, lock):
    # After the swap the temporary directory owns the old generation. Never
    # let its cleanup remove additions that the build does not produce.
    if directory.is_symlink():
        raise ValueError('refusing to replace a linked directory')
    expected = set(os.listdir(pending))
    with os.scandir(directory) as entries:
        for entry in entries:
            if entry.name not in expected or not entry.is_file(follow_symlinks=False):
                raise ValueError(f'unrecognized build output: {entry.name}')
            if entry.name == TAG:
                data = (directory / TAG).read_bytes()
                if not data.startswith(SIGNATURE):
                    raise ValueError('unknown build marker')
                tag = json.loads(data[len(SIGNATURE):])
                if tag['version'] != 1 or tag['lock'] != lock:
                    raise ValueError('unknown build marker')


def publish(directory, files, record, hint=None, *, verified=None, lock=None, cost_ns=None):
    # The per-key lock covers the whole read, build and publish sequence.
    # A failed verification can leave a damaged entry to replace.
    directory.parent.mkdir(parents=True, exist_ok=True)
    if hint:
        verified = compact_outputs(hint, directory, files)
    slot = nullcontext()
    if lock:
        tag = marker(lock, cost_ns, 0)
        slot = admission(directory, files, [len(tag), metadata_size(files, record)], cost_ns=cost_ns)
    with slot, tempfile.TemporaryDirectory(dir=directory.parent) as name:
        pending = Path(name)
        hashes = {}
        for label, path in files.items():
            cloned = copy_output(path, pending / label)
            prior = verified.get(label) if verified else None
            if cloned and prior and same_contents(prior[0], generation(path)):
                hashes[label] = prior[1]
            else:
                hashes[label] = digest(pending / label)
        if record is None:
            # A single program with no other data can be checked by the
            # small native client as well as by the Python worker.
            (pending / 'checksum').write_text(hashes['program'] + '\n')
        else:
            record['digest'] = hashes['program'] if files.keys() == {'program'} else hashes
            record['generation'] = {label: generation(pending / label) for label in files}
            (pending / 'record.json').write_text(json.dumps(record))
        if lock:
            (pending / TAG).write_bytes(tag)
        if directory.is_dir():
            check_replacement(directory, pending, lock)
            # renamex_np(RENAME_SWAP) leaves the old entry in the scratch
            # directory so the usual cleanup removes only this cache entry.
            if _SYSTEM.renamex_np(os.fsencode(pending), os.fsencode(directory), 2):
                raise OSError(f'cannot replace cache entry {directory}')
        else:
            pending.rename(directory)
    if hint:
        remember(hint, directory.name)


def verified_copy(source, destination, expected, saved):
    # clonefile takes the exact bytes of its source. An unchanged nonzero
    # generation after the clone proves it still had the published bytes then.
    # Ordinary copies and files without this guarantee need a full read.
    if copy_output(source, destination) and same_contents(saved, generation(source)):
        return
    if digest(destination) != expected:
        raise ValueError(f'缓存中的编译文件已变化 {source}')


def restore(directory, record, files, prepare=None, *, lock='group'):
    # Prepare and check the whole set before changing any compiler output.
    observed = directory.lstat() if lock else None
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
        # Only unmodified, privately verified copies can supply an input
        # digest to another compiler. Rename preserves the file identity.
        verified = {str(path): [generation(pending / label), hashes[label]]
                    for label, path in files.items()} if not prepare else {}
        if prepare:
            prepare(pending, record)
        for label, path in files.items():
            if path.parent != parent:
                path.parent.mkdir(parents=True, exist_ok=True)
            (pending / label).replace(path)
        if lock:
            metadata = 'checksum' if lock == 'self' else 'record.json'
            record_hit(directory, set(files) | {metadata}, lock, observed)
        return verified


CACHE_ERRORS = (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, ImportError,
                subprocess.CalledProcessError)


def trace(message):
    if os.getenv('AIGIT_WARM_TRACE') == '1':
        print(f'aigit warm: {message}', file=sys.stderr)
