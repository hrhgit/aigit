"""Reserve a project's remaining space before copying optional build outputs."""

from contextlib import contextmanager
import errno
import fcntl
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile


def project_limit(common):
    if str(common) == os.getenv('AIGIT_WARM_COMMON') and 'AIGIT_WARM_PROJECT_LIMIT' in os.environ:
        raw = os.environ['AIGIT_WARM_PROJECT_LIMIT']
    else:
        result = subprocess.run(['git', '--git-dir', str(common), 'config', '--int', '--get',
                                 'aigit-disk.maxProjectSize'], capture_output=True, text=True)
        if result.returncode == 1:
            return None
        result.check_returncode()
        raw = result.stdout.strip()
    if not raw:
        return None
    if not raw.isdecimal():
        raise ValueError('invalid project size limit')
    return int(raw)


def allocation(directory, files, metadata_bytes):
    # The new files coexist with the old generation until the final swap.
    # Charge a complete copy even when the filesystem can share data blocks.
    block = os.statvfs(directory.parent).f_frsize

    def rounded(length):
        return (length + block - 1) // block * block

    size = sum(rounded(n) for n in metadata_bytes)
    for path in files.values():
        info = path.stat()
        size += max(rounded(info.st_size), info.st_blocks * 512)
    return size + block  # the staging directory


@contextmanager
def locked(path, mode):
    with os.fdopen(os.open(path, os.O_RDWR | os.O_NOFOLLOW), 'r+b') as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError('invalid build budget lock')
        fcntl.flock(stream, mode)
        yield


def debit(state, limit, amount, entry):
    # Only the small read/modify/replace is serial. A failed or interrupted
    # publication stays charged until the next measured sweep.
    path = state / 'build-budget.json'
    with locked(state / 'build-debit.lock', fcntl.LOCK_EX):
        if not stat.S_ISREG(path.lstat().st_mode):
            raise ValueError('invalid build budget')
        budget = json.loads(path.read_bytes())
        remaining = budget['remaining']
        if (budget['version'] != 1 or budget['limit'] != limit or
                type(remaining) is not int or not 0 <= remaining <= limit):
            raise OSError(errno.ENOSPC, 'project build budget unavailable')
        previous = budget.get('request') or {}
        if amount > remaining:
            # Only a second miss for the same key can request eviction. A single
            # oversized build must not cause unrelated caches to be discarded.
            budget['request'] = dict(entry=entry, bytes=amount,
                                     repeated=previous.get('entry') == entry)
        else:
            budget['remaining'] -= amount
            if previous.get('entry') == entry:
                budget.pop('request', None)
        with tempfile.TemporaryDirectory(dir=state) as name:
            pending = Path(name) / 'budget'
            pending.write_text(json.dumps(budget))
            pending.replace(path)
        if amount > remaining:
            raise OSError(errno.ENOSPC, 'insufficient space for shared build output')


@contextmanager
def reserve(directory, files, metadata_bytes):
    common = next((p.parent.parent for p in directory.parents
                   if p.name == 'v1' and p.parent.name == 'aigit-build-cache'), None)
    # Standalone block-sharing calls can target a private scratch directory.
    limit = project_limit(common) if common is not None else None
    if limit is None:
        yield True
        return
    state = common / 'aigit' / 'disk'
    if state.parent.is_symlink() or state.is_symlink():
        raise ValueError('invalid project budget directory')
    gate = state / 'build-budget.lock'
    # A repo checkout can advance before the installed disk plugin. The first
    # measuring sweep creates the permanent gate to start shared accounting.
    # Once started, even a missing or damaged balance blocks new publications.
    if not os.path.lexists(gate) and not os.path.lexists(state / 'build-budget.json'):
        if os.getenv('AIGIT_WARM_TRACE') == '1':
            print('aigit warm: saving before the first budget sweep; no credit issued yet',
                  file=sys.stderr)
        yield True
        return
    amount = allocation(directory, files, metadata_bytes)
    # Sweeps take this exclusively just at the two accounting boundaries.
    # Waiting compilers hold no per-sweep lock while actually compiling.
    with locked(gate, fcntl.LOCK_SH):
        entry = directory.relative_to(common / 'aigit-build-cache' / 'v1').as_posix()
        debit(state, limit, amount, entry)
        yield True
