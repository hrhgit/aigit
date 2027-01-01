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
def locked(path, mode, *, create=False):
    flags = os.O_RDWR | os.O_NOFOLLOW | (os.O_CREAT if create else 0)
    with os.fdopen(os.open(path, flags, 0o644), 'r+b') as stream:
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
        previous = (budget.get('request') or {}).get('entry')
        if amount > remaining:
            # Keep one outstanding request across unrelated misses (A,B,A,B).
            # A sweep retires it after consideration or a round without reuse.
            if not entry or amount > limit or previous not in (None, entry):
                raise OSError(errno.ENOSPC, 'insufficient space for shared build output')
            budget['request'] = dict(entry=entry, bytes=amount, repeated=previous == entry)
        else:
            budget['remaining'] -= amount
            if entry and previous == entry:
                budget.pop('request', None)
        with tempfile.TemporaryDirectory(dir=state) as name:
            pending = Path(name) / 'budget'
            pending.write_text(json.dumps(budget))
            pending.replace(path)
        if amount > remaining:
            raise OSError(errno.ENOSPC, 'insufficient space for shared build output')


@contextmanager
def reserve(directory, files, metadata_bytes, *, reclaim):
    common = next((p.parent.parent for p in directory.parents
                   if p.name == 'v1' and p.parent.name == 'aigit-build-cache'), None)
    # Standalone block-sharing calls can target a private scratch directory.
    limit = project_limit(common) if common is not None else None
    if limit is None:
        yield
        return
    state = common / 'aigit' / 'disk'
    if state.parent.is_symlink() or state.is_symlink():
        raise ValueError('invalid project budget directory')
    state.mkdir(parents=True, exist_ok=True)
    amount = allocation(directory, files, metadata_bytes)
    # An older installed disk plugin cannot issue credit. The first measuring
    # sweep drains these early publications before creating the debit lock.
    with locked(state / 'build-budget.lock', fcntl.LOCK_SH, create=True):
        if os.path.lexists(state / 'build-debit.lock') or os.path.lexists(state / 'build-budget.json'):
            entry = directory.relative_to(common / 'aigit-build-cache' / 'v1').as_posix()
            debit(state, limit, amount, entry if reclaim else None)
        elif os.getenv('AIGIT_WARM_TRACE') == '1':
            print('aigit warm: saving before the first budget sweep; no credit issued yet',
                  file=sys.stderr)
        yield
