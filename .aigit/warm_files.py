"""Bring a stored file to its caller and tell whether a file has changed.

The only filesystem-dependent part of the cache. Clone where the system can
(APFS, btrfs, XFS). Everywhere else, e.g. ext4 or a plain NTFS volume, write
a private copy. A caller treats any failure here as a missing entry.
"""

import ctypes
import fcntl
import hashlib
import os
import shutil
import struct
import sys
import time


_SYSTEM = ctypes.CDLL(None)


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


if sys.platform == 'darwin':
    # Darwin getattrlist(2): returned attributes, device, creation time, data
    # generation, file ID. Attributes are packed on four-byte boundaries.
    _ATTRS = 0x80000000 | 0x02 | 0x200 | 0x80000 | 0x02000000
    _REQUEST = struct.pack('=HHIIIII', 5, 0, _ATTRS, 0, 0, 0, 0)
    _REPLY = struct.Struct('=II16xIqqIQ')

    def generation(path):
        # GEN_COUNT is meaningful only on the same file. Zero (e.g. writable
        # mappings) and unavailable fields both require reading the contents.
        # A hard link changes ctime but neither this count nor the file ID.
        data = ctypes.create_string_buffer(_REPLY.size)
        if _SYSTEM.getattrlist(os.fsencode(path), _REQUEST, data, len(data), 0x20):
            return None
        size, mask, device, born, born_ns, count, file = _REPLY.unpack_from(data)
        if size != _REPLY.size or mask != _ATTRS or count == 0:
            return None
        return [device, file, born, born_ns, count]

    def clone(source, destination):
        # clonefile preserves permissions and gives each caller independent writes.
        return _SYSTEM.clonefile(os.fsencode(source), os.fsencode(destination), 0) == 0

    def copy_metadata(source, destination):
        # copyfile.h: COPYFILE_METADATA = ACL | STAT | XATTR.
        return _SYSTEM.copyfile(os.fsencode(source), os.fsencode(destination), None, 7) == 0

    def exchange(first, second):
        # renamex_np(RENAME_SWAP)
        return _SYSTEM.renamex_np(os.fsencode(first), os.fsencode(second), 2) == 0
else:
    _FICLONE = 0x40049409
    _TICK = 20_000_000  # longer than one kernel clock tick
    _precise = {}
    _copies_only = set()

    def _every_write_counts(device, folder):
        # Since Linux 6.13 the first change after a stat gets its own ctime.
        # Older kernels and some filesystems reuse the time of the last tick.
        # Ask the filesystem itself, with a file that never has a name.
        if device not in _precise:
            try:
                fd = os.open(folder, os.O_TMPFILE | os.O_RDWR)
            except OSError:
                return False
            try:
                times = set()
                for _ in range(8):
                    os.write(fd, b'0')
                    times.add(os.fstat(fd).st_ctime_ns)
                _precise[device] = len(times) == 8
            finally:
                os.close(fd)
        return _precise[device]

    def generation(path):
        # Programs cannot set ctime. It also moves on a hard link or rename,
        # which only costs another read. A time in the current tick may still
        # cover a later write, unless the filesystem is known to be precise.
        try:
            info = os.stat(path)
        except OSError:
            return None
        if (time.time_ns() - info.st_ctime_ns < _TICK
                and not _every_write_counts(info.st_dev, path.parent)):
            return None
        return [info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns]

    def clone(source, destination):
        pair = os.stat(source).st_dev, os.stat(destination.parent).st_dev
        if pair in _copies_only:
            return False
        try:
            with source.open('rb') as old, destination.open('xb') as new:
                fcntl.ioctl(new, _FICLONE, old.fileno())
        except OSError:
            _copies_only.add(pair)
            destination.unlink(missing_ok=True)
            return False
        shutil.copystat(source, destination)
        return True

    def copy_metadata(source, destination):
        shutil.copystat(source, destination)
        return True

    def exchange(first, second):
        # renameat2(AT_FDCWD, ..., RENAME_EXCHANGE)
        return _SYSTEM.renameat2(-100, os.fsencode(first), -100, os.fsencode(second), 2) == 0


def same_contents(before, after):
    return bool(after and before == after)


def fetch(source, destination):
    # A clone has exactly the bytes of its source. For a copy, give the digest
    # of the bytes that were written, so they need not be read a second time.
    if clone(source, destination):
        return True, None
    checksum = hashlib.sha256()
    chunk = memoryview(bytearray(1 << 20))
    with source.open('rb', buffering=0) as old, destination.open('xb', buffering=0) as new:
        while size := old.readinto(chunk):
            data = chunk[:size]
            checksum.update(data)
            while data:
                data = data[new.write(data):]
    shutil.copystat(source, destination)
    return False, checksum.hexdigest()
