"""Exercise cooperative publication against the actual disk plugin in a scratch repo."""

from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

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
    git('config', 'aigit-disk.idle', '0')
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

    def available():
        status = json.loads(subprocess.check_output([disk, 'status', '--json'], cwd=root))
        return status['project']['build_remaining']

    def request(_, target=directory, *, reclaim=True):
        try:
            with reserve(target, files, [200, 65], reclaim=reclaim):
                return True
        except (OSError, ValueError):
            return False

    def during_scan(name, admitted):
        pause = root.parent / name
        pause.mkdir()
        env = dict(os.environ, AIGIT_DISK_TEST_PAUSE=f'before_sweep_lock:{pause}')
        with subprocess.Popen([disk, 'clean', '--json'], cwd=root, env=env,
                              stdout=subprocess.PIPE) as cleaner:
            try:
                while not (pause / 'reached').exists():
                    assert cleaner.poll() is None, 'sweep exited before reaching the pause'
                    time.sleep(0.01)
                assert request(0) == admitted
            finally:
                (pause / 'go').touch()
            report = json.loads(cleaner.communicate()[0])
            assert cleaner.returncode == 0
        assert remaining() == report['project']['remaining'] - (charge if admitted else 0)
        return report

    assert sweep(preview=True)['dry_run'] and available() is None and not budget.exists()
    assert request(0) and not budget.exists(), 'previews must not activate a write protocol'
    report = during_scan('activation', False)
    before = remaining()
    assert before == report['project']['remaining'] and charge < before < 2 * charge
    with ThreadPoolExecutor(max_workers=8) as pool:
        assert sum(pool.map(request, range(8))) == 1
    assert available() == remaining() == before - charge
    assert sweep(preview=True)['dry_run'] and remaining() == before - charge
    # Simulate a publication that stopped after the debit. Only a complete
    # measurement can release this space again.
    assert sweep()['project']['remaining'] == remaining() > charge
    during_scan('active', True)
    assert not request(0), 'a concurrent grant was issued again at the end of the sweep'
    sweep()
    with (state / 'build-budget.lock').open('rb') as gate:
        with reserve(directory, files, [200, 65], reclaim=True):
            try:
                fcntl.flock(gate, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise AssertionError('sweep crossed an unfinished publication')
    git('config', 'aigit-disk.maxProjectSize', '32m')
    assert available() is None and not request(0), 'old limit must not supply new credit'
    sweep()
    assert request(0) and request(1) and not request(2)
    git('config', '--unset', 'aigit-disk.maxProjectSize')
    assert request(0)
    sweep()
    assert not budget.exists()
    print('first scan and concurrent debit protected, 1 of 8 admitted, interrupted charge recovered, 2 of 3 after resize')

    # Existing cheap build fills the project but does not exceed its quota.
    # Only repeated denied requests justify making space in advance.
    old = cache / ('b' * 64)
    old.mkdir()
    old.with_suffix('.lock').touch()
    tag = dict(version=1, cost_ns=1, hits=0, lock='self')
    signature = 'Signature: 8a477f597d28d172789f06886806bc55\n'
    (old / 'CACHEDIR.TAG').write_text(signature + json.dumps(tag) + '\n')
    (old / 'program').write_bytes(output.read_bytes())
    (old / 'checksum').write_text('0' * 64 + '\n')
    git('config', 'aigit-disk.maxProjectSize', '24m')
    assert not sweep()['cleaned'] and remaining() < charge
    assert not request(0, reclaim=False) and not request(1, reclaim=False)
    assert 'request' not in json.loads(budget.read_bytes()) and not sweep()['cleaned']
    other = cache / ('c' * 64)
    assert not request(0, other) and not sweep()['cleaned'] and not sweep()['cleaned']
    assert 'request' not in json.loads(budget.read_bytes()), 'a stale request should retire'
    assert not request(0) and not request(1, other) and not sweep()['cleaned']
    assert not request(0) and not request(1, other)
    with old.with_suffix('.lock').open('rb') as held:
        fcntl.flock(held, fcntl.LOCK_SH)
        assert not sweep(preview=True)['cleaned']
    assert sweep(preview=True)['cleaned'][0]['path'] == str(old) and old.exists()
    assert sweep()['cleaned'][0]['path'] == str(old) and not old.exists()
    assert request(0)
    budget.unlink()
    assert available() is None and not request(0)
    sweep()
    budget.write_text('{')
    assert available() is None and not request(0)
    assert sweep()['project']['remaining'] == available() == remaining() > charge
    unknown = json.dumps(dict(version=2, limit=24 << 20, remaining=24 << 20))
    budget.write_text(unknown)
    rejected = subprocess.run([disk, 'clean', '--json'], cwd=root, capture_output=True)
    assert rejected.returncode and budget.read_text() == unknown and not request(0)
    print('interleaved requests: only the idle build was reclaimed; damaged ledger remeasured')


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
