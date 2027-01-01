"""Keep Rust's source-level debugging working after a move on macOS."""

import json
import os
from pathlib import Path
import plistlib
import shutil
import struct
import tempfile
import uuid

from warm import record_hit, restore


def identifier(binary):
    # Match the program to its dSYM using LC_UUID, just as LLDB does.
    with binary.open('rb') as stream:
        magic, _, _, _, count, _, _, _ = struct.unpack('<8I', stream.read(32))
        if magic != 0xfeedfacf:
            raise ValueError('expected a native 64-bit Mach-O')
        for _ in range(count):
            tag, size = struct.unpack('<II', stream.read(8))
            if tag == 0x1b and size == 24:
                return str(uuid.UUID(bytes=stream.read(16))).upper()
            if size < 8:
                break
            stream.seek(size - 8, os.SEEK_CUR)
    raise ValueError('missing Mach-O UUID')


def binary_path(path):
    return ("'" + str(path).replace("'", "''") + "'").encode()


def localize(file, old, program):
    # dsymutil's YAML has one absolute path in the header. Keep the entries
    # on a block boundary so moving to a longer path usually writes just one
    # block. YAML ignores whitespace after the quoted pathname.
    with file.open('r+b') as stream:
        preamble = stream.readline() + stream.readline()
        line = stream.readline()
        if (not line.startswith(b'binary-path:') or not line.rstrip().endswith(binary_path(old))
                or stream.readline().rstrip() != b'relocations:'):
            raise ValueError('unrecognized relocation header')
        header = preamble + line.rstrip().removesuffix(binary_path(old)) + binary_path(program)
        block = os.fstat(stream.fileno()).st_blksize
        size = (len(header) // block + 1) * block
        original = len(preamble) + len(line)
        if original >= size and original % block == 0:
            if old == program:
                return
            stream.seek(0)
            stream.write(header.ljust(original - 1) + b'\n')
        else:
            # The first alignment can touch the original compiler output.
            # Replace it only after writing the complete adjusted file.
            stream.seek(original)
            with tempfile.TemporaryDirectory(dir=file.parent) as name:
                pending = Path(name) / 'relocations'
                with pending.open('wb') as target:
                    target.write(header.ljust(size - 1) + b'\n')
                    shutil.copyfileobj(stream, target)
                shutil.copymode(file, pending)
                pending.replace(file)


class Symbols:
    def __init__(self, program, is_test, env):
        self.program = program
        bundle = program.with_suffix('.dSYM')
        self.resources = bundle / 'Contents/Resources'
        arch = 'aarch64' if os.uname().machine == 'arm64' else 'x86_64'
        self.files = {
            'info': bundle / 'Contents/Info.plist',
            'dwarf': self.resources / 'DWARF' / program.name,
            'relocations': self.resources / 'Relocations' / arch / (program.name + '.yml'),
            'program': program,
        }
        self.alias = None
        if not is_test:
            # Cargo exposes the main executable under its original (hyphenated)
            # name. Mirror Cargo's own relative dSYM link for this output only.
            name = env['CARGO_BIN_NAME']
            profile = program.parents[4]
            if name.replace('-', '_') != program.name or 'CARGO_BUILD_BUILD_DIR' in env:
                raise ValueError('unknown location for the final binary')
            self.alias = profile / (name + '.dSYM')
            self.target = bundle.relative_to(profile)
            if os.path.lexists(self.alias):
                old = self.alias.readlink().parts
                # Cargo uses a new hash directory when features change. Only
                # replace a relative alias into this binary's own build tree.
                if (len(old) != 5 or old[:2] != self.target.parts[:2]
                        or old[3:] != self.target.parts[3:] or not old[2].isalnum()):
                    raise ValueError('existing debug bundle for another target')

    def locate(self, program, dwarf):
        # UUID-specific files let different worktrees share every code and
        # debug byte, while the debugger always reads the local sources.
        current = identifier(program)
        if current != identifier(dwarf):
            raise ValueError('debug information belongs to a different executable')
        mapping = dict(DBGVersion='3', DBGSourcePathRemapping={'.': str(Path.cwd())})
        self.resources.mkdir(parents=True, exist_ok=True)
        (self.resources / (current + '.plist')).write_bytes(plistlib.dumps(mapping))
        if self.alias and (not self.alias.is_symlink() or self.alias.readlink() != self.target):
            with tempfile.TemporaryDirectory(dir=self.alias.parent) as name:
                pending = Path(name) / 'alias'
                pending.symlink_to(self.target)
                pending.replace(self.alias)

    def built(self):
        self.locate(self.program, self.files['dwarf'])
        localize(self.files['relocations'], self.program, self.program)

    def prepare(self, pending, record):
        old = Path(record['folder']) / self.program.name
        if old != self.program:
            localize(pending / 'relocations', old, self.program)
        self.locate(pending / 'program', pending / 'dwarf')

    def restore(self, directory, record):
        if 'shared' in record:
            # A repaired link can have a new UUID. The input key stays the
            # same. Verify the current link as a unit, including its own dSYM.
            identity = record['shared']
            if len(identity) != 64 or any(c not in '0123456789abcdef' for c in identity):
                raise ValueError('invalid link identity')
            observed = directory.lstat()
            link = directory.parent / 'links' / identity
            original = json.loads((link / 'record.json').read_bytes())
            if original.get('link') != identity:
                raise ValueError('shared link changed')
            restore(link, original, self.files, self.prepare)
            record_hit(directory, {'record.json'}, 'group', observed)
        else:
            restore(directory, record, self.files, self.prepare)
