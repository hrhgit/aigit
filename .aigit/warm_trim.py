"""Keep the stored build outputs below a fixed total size.

aigit-disk also cleans these entries when the disk itself runs low. Without
this limit, a filesystem that cannot clone would fill up to that line first.
"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


TAG = 'Signature: 8a477f597d28d172789f06886806bc55\n'


def limit(root):
    common = root.parent.parent
    if str(common) == os.getenv('AIGIT_WARM_COMMON') and 'AIGIT_WARM_MAX_SIZE' in os.environ:
        raw = os.environ['AIGIT_WARM_MAX_SIZE']
    else:
        saved = subprocess.run(['git', 'config', '--type=int', 'aigit-warm.maxSize'], cwd=root,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        raw = saved.stdout if saved.returncode == 0 else ''
    if raw:
        return int(raw)
    # The project budget already selects entries using their rebuild cost.
    # Never impose a second default eviction order on that store.
    from warm_budget import project_limit
    if project_limit(common) is not None:
        return None
    return min(20 << 30, shutil.disk_usage(root).total // 16)


def size(directory):
    return sum(item.stat().st_blocks * 512 for item in directory.iterdir())


def entries(folder):
    # Stop at each tagged entry. Anything else is a lock, a small index, a
    # tool still in use, or the scratch directory of a running publisher.
    for item in os.scandir(folder):
        if not item.is_dir(follow_symlinks=False):
            continue
        path = Path(item.path)
        try:
            if item.name.startswith('tmp'):
                if time.time() - item.stat().st_mtime > 86400:
                    try:
                        path.rmdir()  # only empty abandoned staging directories
                    except OSError:
                        pass
                continue
            try:
                stamp = (path / 'CACHEDIR.TAG').stat().st_mtime_ns
            except FileNotFoundError:
                yield from entries(path)
                continue
            yield stamp, size(path), path
        except FileNotFoundError:
            continue  # aigit-disk or another owner was faster


def remove_entry(path, destination, stamp):
    # Use the same lock and file set as aigit-disk's build entries. A writer
    # can hold a group lock while accounting for another result. Never wait.
    from warm import turn
    tag = path / 'CACHEDIR.TAG'
    try:
        signature, line = tag.read_text().splitlines()
        info = json.loads(line)
        if signature != TAG.rstrip() or info['version'] != 1:
            return False
        if info['lock'] == 'self':
            owner = path
        elif info['lock'] == 'group':
            owner = path.parent.parent if path.parent.name == 'links' else path.parent
        else:
            return False
        with turn(owner, wait=False):
            if tag.stat().st_mtime_ns != stamp:
                return False
            entries = list(path.iterdir())
            if any(p.is_symlink() or not p.is_file() for p in entries):
                return False
            files = {p.name for p in entries} - {tag.name}
            if files != {'program', 'checksum'}:
                record = json.loads((path / 'record.json').read_bytes())
                digest = record['digest']
                outputs = {'program'} if isinstance(digest, str) else set(digest.keys())
                if files != outputs | {'record.json'}:
                    return False
            path.rename(destination)
            return True
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


def trim(root, most):
    # Oldest use first, down to some slack so that the next few results do
    # not each need another scan. A reader keeps the files it has open. If it
    # has yet to open one, it finds the entry gone and compiles.
    found = sorted(entries(root))
    total = sum(item[1] for item in found)
    if total <= most:
        return total
    with tempfile.TemporaryDirectory(dir=root) as name:
        for number, (stamp, used, path) in enumerate(found):
            if total <= most * 4 // 5:
                break
            if remove_entry(path, Path(name) / str(number), stamp):
                total -= used
    return total


def account(root, directory, turn, remember):
    # A running total avoids a scan per result. Entries removed elsewhere only
    # make it too high, which brings the next scan and the right number.
    most = limit(root)
    if most is None:
        return
    ledger = root / 'usage'
    with turn(ledger):
        try:
            total = int(ledger.read_text()) + size(directory)
        except (FileNotFoundError, ValueError):
            total = None
        if total is None or total > most:
            total = trim(root, most)
        remember(ledger, total)
