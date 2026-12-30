"""Inputs and rebuild estimates for the AIGit Cargo 1.100 APFS trial."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import stat
import struct
import subprocess
import tomllib


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sources(root, *, built=False):
    """Take an exact inventory of an exported tree, including files outside packages."""
    result = {}
    todo = ['']
    while todo:
        folder = todo.pop()
        with os.scandir(root / folder) as entries:
            for entry in entries:
                name = os.path.join(folder, entry.name)
                mode = entry.stat(follow_symlinks=False).st_mode
                if name == 'target' and built and stat.S_ISDIR(mode):
                    continue
                if name in ('.git', 'target') or not (stat.S_ISREG(mode) or stat.S_ISDIR(mode)):
                    raise ValueError(f'expected an exported source tree, found {entry.path}')
                if stat.S_ISDIR(mode):
                    todo.append(name)
                else:
                    result[name] = [stat.S_IMODE(mode), digest(Path(entry.path))]
    if 'Cargo.toml' not in result:
        raise ValueError(f'no Cargo.toml in {root}')
    return result


# Darwin sys/attr.h. Request NAME, OBJTYPE, MODTIME, CHGTIME, FILEID and the
# returned attribute mask. FILE_DATALENGTH (not TOTALSIZE) matches st_size.
_COMMON = 0x01 | 0x08 | 0x400 | 0x800 | 0x02000000 | 0x80000000
_DATA_LENGTH = 0x200
_ATTRIBUTES = struct.pack('=HHIIIII', 5, 0, _COMMON, 0, 0, _DATA_LENGTH, 0)
# 64-bit macOS packs attributes on four-byte boundaries. The name offset is
# relative to the reference just after the length and five returned masks.
_NAME_REF = 24
_HEADER = struct.Struct('=II8xI4xiIIqqqqQ')
_LENGTH = struct.Struct('=q')


def _build_entries(folder, read_batch, buffer):
    """Read all entries, retaining exactly the fields in the existing stamp."""
    fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        while True:
            count = read_batch(fd, _ATTRIBUTES, buffer, len(buffer), 0)
            if count < 0:
                error = ctypes.get_errno()
                raise OSError(error, os.strerror(error), folder)
            if count == 0:
                return
            pos = 0
            for _ in range(count):
                (length, flags, file_flags, offset, size, kind, mtime, mns,
                 ctime, cns, inode) = _HEADER.unpack_from(buffer, pos)
                if flags != _COMMON:
                    raise ValueError(f'incomplete build file attributes in {folder}')
                start = pos + _NAME_REF + offset
                name = os.fsdecode(buffer[start:start + size - 1])
                if kind == 2:  # VDIR
                    yield name, None
                elif kind == 1 and file_flags == _DATA_LENGTH:  # VREG
                    data_len, = _LENGTH.unpack_from(buffer, pos + _HEADER.size)
                    yield name, (inode, ctime * 10**9 + cns, data_len, mtime * 10**9 + mns)
                else:
                    raise ValueError(f'unexpected build file or missing size: {folder / name}')
                pos += length
    finally:
        os.close(fd)


def target_stamp(target):
    """Check the original APFS tree before cloning, since clones get new file IDs."""
    read_batch = ctypes.CDLL(None, use_errno=True).getattrlistbulk
    read_batch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_void_p,
                           ctypes.c_size_t, ctypes.c_uint64]
    buffer = ctypes.create_string_buffer(64 * 1024)
    checksum = hashlib.sha256()
    count = 0
    todo = ['']
    while todo:
        folder = todo.pop()
        for name, stamp in sorted(_build_entries(target / folder, read_batch, buffer)):
            path = os.path.join(folder, name)
            if stamp is None:
                todo.append(path)
            else:
                checksum.update(os.fsencode(path) + b'\0' + str(stamp).encode())
                count += 1
    return count, checksum.hexdigest()


def settings(work, env, command, files):
    home = Path(env.get('CARGO_HOME', Path(env['HOME']) / '.cargo'))
    locations = [home, *(parent / '.cargo' for parent in work.parents)]
    configs = {str(p): digest(p) for folder in locations for p in
               (folder / 'config', folder / 'config.toml') if p.is_file()}
    inputs = {name: value for name, value in files.items()
              if Path(name).name in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain', 'rust-toolchain.toml')
              or name.startswith('.cargo/')}
    versions = [subprocess.check_output([tool, '-Vv'], env=env, cwd=work.parent, text=True)
                for tool in ('cargo', 'rustc')]
    data = [str(work), command, env, versions, configs, inputs]
    return hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest()


def differences(before, after):
    return {p for p in before.keys() | after.keys() if before.get(p) != after.get(p)}


def synchronize(source, work, before, wanted):
    # Remove old files first, including empty ancestors in a file/directory swap.
    for name in before.keys() - wanted.keys():
        path = work / name
        path.unlink()
        parent = path.parent
        while parent != work and not any(parent.iterdir()):
            parent.rmdir()
            parent = parent.parent
    for name, (mode, checksum) in wanted.items():
        if before.get(name) == [mode, checksum]:
            continue
        dest = work / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.unlink(missing_ok=True)
        # Never inherit an older checkout's mtime for changed contents.
        shutil.copyfile(source / name, dest)
        dest.chmod(mode)
        os.utime(dest, None)
    if sources(work, built=True) != wanted:
        raise ValueError('materialized files differ from requested source snapshot')


def relative(work, name):
    # Rust emits e.g. crates/aigit-store/tests/../../../formal/store-golden.json.
    return str(Path(os.path.normpath(work / name)).relative_to(work))


def unit_inputs(work, folder, manifest, fp, details):
    paths = {manifest}
    watches = []
    if fp.name.startswith('run-'):
        for entry in details['local']:
            if 'RerunIfChanged' in entry:
                for name in entry['RerunIfChanged']['paths']:
                    watches.append(relative(work, Path(manifest).parent / name))
    else:
        depfile, = (folder / 'out').glob('*.d')
        lines = depfile.read_text().splitlines()
        for name in shlex.split(lines[0].split(': ', 1)[1]):
            paths.add(relative(work, name))
    return paths, watches


def index(work, artifacts, files):
    """Read local Rust inputs, build-script watches and Cargo dependency edges."""
    local = [a for a in artifacts if a['package_id'].startswith('path+')]
    manifests = {relative(work, a['manifest_path']) for a in local}
    packages = {tomllib.loads((work / m).read_text())['package']['name']: m for m in manifests}
    units = {}
    generated = {}
    build = work / 'target/debug/build'
    for package, manifest in packages.items():
        for fp in (build / package).glob('*/fingerprint/*.json'):
            folder = fp.parent.parent
            details = json.loads(fp.read_text())
            paths, watches = unit_inputs(work, folder, manifest, fp, details)
            for name in paths - files.keys():
                if not name.startswith('target/'):
                    raise ValueError(f'unknown input of {fp}: {name}')
                generated[name] = digest(work / name)
            # Cargo encodes each dependency's fingerprint as a little-endian u64.
            deps = [dep[3].to_bytes(8, 'little').hex() for dep in details['deps']]
            key = fp.with_suffix('').read_text().strip()
            if key in units:
                raise ValueError(f'ambiguous Cargo fingerprint: {fp}')
            run = fp.name.startswith('run-')
            marker = folder / 'run/invoked.timestamp' if run else fp.with_name('invoked.timestamp')
            units[key] = dict(package=package, inputs=sorted(paths), watches=watches,
                              deps=deps, marker=str(marker.relative_to(work)), run=run)
    if not local or sum(not u['run'] for u in units.values()) != len(local):
        raise ValueError('incomplete workspace input records, check Cargo layout and package names')
    return units, generated


def affected(units, changes):
    stale = set()
    for key, unit in units.items():
        if not changes.isdisjoint(unit['inputs']) or any(
            path == watch or path.startswith(watch + '/')
            for watch in unit['watches'] for path in changes
        ):
            stale.add(key)
    pending = list(stale)
    reverse = {}
    for key, unit in units.items():
        for dep in unit['deps']:
            reverse.setdefault(dep, []).append(key)
    while pending:
        for consumer in reverse.get(pending.pop(), []):
            if consumer not in stale:
                stale.add(consumer)
                pending.append(consumer)
    return [units[key] for key in stale]
