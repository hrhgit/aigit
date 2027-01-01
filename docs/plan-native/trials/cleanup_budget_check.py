"""Exercise cooperative publication against the actual disk plugin in a scratch repo."""

from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / '.aigit'))
from warm_budget import allocation, reserve


def check(root, disk):
    def git(*args):
        subprocess.run(['git', *args], cwd=root, check=True)

    def sweep(preview=False):
        args = ['clean', '--json']
        if preview:
            args.append('-n')
        return json.loads(subprocess.check_output([disk, *args], cwd=root))

    git('init', '-q')
    git('config', 'aigit-disk.minFree', '0%')
    git('config', 'aigit-disk.maxProjectSize', '24m')
    state = root / '.git/aigit/disk'
    budget = state / 'build-budget.json'
    cache = root / '.git/aigit-build-cache/v1/test'
    cache.mkdir(parents=True)
    output = root.parent / 'program'
    output.write_bytes(b'a' * (14 << 20))
    files = {'program': output}
    directory = cache / ('a' * 64)
    charge = allocation(directory, files, [200, 65])

    def remaining():
        return json.loads(budget.read_bytes())['remaining']

    def request(_):
        try:
            with reserve(directory, files, [200, 65]):
                return True
        except OSError:
            return False

    assert sweep(preview=True)['dry_run'] and not budget.exists()
    assert not request(0), 'no measured balance yet'
    report = sweep()
    before = remaining()
    assert before == report['project']['remaining'] and charge < before < 2 * charge
    with ThreadPoolExecutor(max_workers=8) as pool:
        assert sum(pool.map(request, range(8))) == 1
    assert remaining() == before - charge
    assert sweep(preview=True)['dry_run'] and remaining() == before - charge
    # Simulate a publication that stopped after the debit. Only a complete
    # measurement can release this space again.
    assert sweep()['project']['remaining'] == remaining() > charge
    with (state / 'build-budget.lock').open('rb') as gate:
        with reserve(directory, files, [200, 65]):
            try:
                fcntl.flock(gate, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise AssertionError('sweep crossed an unfinished publication')
    git('config', 'aigit-disk.maxProjectSize', '32m')
    assert not request(0), 'old limit must not supply new credit'
    sweep()
    assert request(0) and request(1) and not request(2)
    git('config', '--unset', 'aigit-disk.maxProjectSize')
    assert request(0)
    sweep()
    assert not budget.exists()
    print('build budget: 1 of 8 admitted, interrupted charge recovered, 2 of 3 after resize')


if __name__ == '__main__':
    disk = Path(sys.argv[1]).resolve(strict=True)
    image = Path(sys.argv[2]).resolve(strict=True)
    if not image.is_mount():
        raise SystemExit('pass the mounted scratch image as the second argument')
    for key in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_COMMON_DIR', 'GIT_CONFIG_COUNT',
                'AIGIT_DIR', 'AIGIT_WARM_COMMON', 'AIGIT_WARM_PROJECT_LIMIT'):
        os.environ.pop(key, None)
    with tempfile.TemporaryDirectory(dir=image) as temp:
        repo = Path(temp) / 'repo'
        repo.mkdir()
        check(repo, disk)
