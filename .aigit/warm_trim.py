"""Keep the stored build outputs below a fixed total size.

aigit-disk also cleans these entries when the disk itself runs low. Without
this limit, a filesystem that cannot clone would fill up to that line first.
"""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


TAG = 'Signature: 8a477f597d28d172789f06886806bc55\n'


def limit(root):
    saved = subprocess.run(['git', 'config', '--type=int', 'aigit-warm.maxSize'], cwd=root,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    if saved.returncode == 0:
        return int(saved.stdout)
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
                    shutil.rmtree(path)  # left by a killed process
                continue
            try:
                stamp = (path / 'CACHEDIR.TAG').stat().st_mtime_ns
            except FileNotFoundError:
                yield from entries(path)
                continue
            yield stamp, size(path), path
        except FileNotFoundError:
            continue  # aigit-disk or another owner was faster


def trim(root, most):
    # Oldest use first, down to some slack so that the next few results do
    # not each need another scan. A reader keeps the files it has open. If it
    # has yet to open one, it finds the entry gone and compiles.
    found = sorted(entries(root))
    total = sum(item[1] for item in found)
    if total <= most:
        return total
    with tempfile.TemporaryDirectory(dir=root) as name:
        for number, (_, used, path) in enumerate(found):
            if total <= most * 4 // 5:
                break
            try:
                path.rename(Path(name) / str(number))
            except FileNotFoundError:
                pass
            total -= used
    return total


def account(root, directory, turn, remember):
    # A running total avoids a scan per result. Entries removed elsewhere only
    # make it too high, which brings the next scan and the right number.
    ledger = root / 'usage'
    with turn(ledger):
        most = limit(root)
        try:
            total = int(ledger.read_text()) + size(directory)
        except (FileNotFoundError, ValueError):
            total = None
        if total is None or total > most:
            total = trim(root, most)
        remember(ledger, total)
