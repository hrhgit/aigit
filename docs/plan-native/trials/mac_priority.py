"""Use eight independent workers, reading their counters only at test boundaries."""

import mmap
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time

from mac_packages import execute, tests
from mac_measure import Trial, archive, check_disk


def worker(path, slot, priority, parent):
    os.setpriority(os.PRIO_PROCESS, 0, priority)
    assert os.getpriority(os.PRIO_PROCESS, 0) == priority
    with open(path, 'r+b') as file, mmap.mmap(file.fileno(), 0) as state:
        count = 0
        while not state[0] and os.getppid() == parent:
            sum(range(10000))
            count += 1
            struct.pack_into('Q', state, slot * 128, count)


def counters(state):
    return [struct.unpack_from('Q', state, slot * 128)[0] for slot in range(1, 9)]


def run_loaded(trial, label, entries, env):
    if label == 'solo':
        return execute(trial, entries, env, repeats=2)
    timeout = label == 'timeout'
    priority = 19 if label == 'nice19' else 0
    with tempfile.NamedTemporaryFile(dir=trial.root) as file:
        file.truncate(1280)
        with mmap.mmap(file.fileno(), 0) as state:
            workers = []
            try:
                for slot in range(1, 9):
                    workers.append(subprocess.Popen([sys.executable, '-B', __file__, 'worker',
                                                     file.name, str(slot), str(priority), str(os.getpid())]))
                while not all(counters(state)):
                    if any(p.poll() is not None for p in workers):
                        raise RuntimeError('worker did not start')
                    time.sleep(.005)
                time.sleep(1)
                before = counters(state)
                start = time.monotonic()
                result = execute(trial, entries, env, prefix=['nice', '-n', '19'] if timeout else [],
                                 repeats=1 if timeout else 2)
                after = counters(state)
                elapsed = time.monotonic() - start
            finally:
                state[0] = 1
                codes = [p.wait() for p in workers]
            work = [b - a for a, b in zip(before, after)]
            if any(codes) or min(work) <= 0:
                raise RuntimeError('incomplete background work')
            return dict(result, work=sum(work), per_second=round(sum(work) / elapsed, 1),
                        interval=round(elapsed, 4), workers=work)


def once(root, label, index, action):
    for r in archive(root):
        if r['label'] == label and r['index'] == index and not r['conflicts']:
            return r
    start = time.monotonic()
    while time.monotonic() - start < 600:
        result = Trial(root, label, index).run(action)
        if result:
            return result
    raise SystemExit('ten minutes of conflicts')


def compare(root, mode):
    selected = 'plugin-kit' if mode == 'timeout' else 'graph'
    entries, env = tests(root, selected)
    orders = [('solo', 'normal', 'nice19'), ('normal', 'nice19', 'solo'), ('nice19', 'solo', 'normal')]
    for index in range(4):
        for label in (['timeout'] if mode == 'timeout' else orders[(index - 1) % 3]):
            result = once(root, label, index, lambda t: run_loaded(t, label, entries, env))
            for n, case in enumerate(result['failed']):
                failed = [(name, binary) for name, binary in entries
                          if f'test {case} ... FAILED' in (root / f'{label}-{index}-{name}.log').read_text()]
                if len(failed) != 1:
                    raise ValueError(case)
                once(root, f'retry-{label}-{n}', index,
                     lambda t: execute(t, failed, env, filters=[case, '--exact']))


if __name__ == '__main__':
    if sys.argv[1] == 'worker':
        worker(sys.argv[2], *map(int, sys.argv[3:]))
    else:
        check_disk()
        compare(Path(sys.argv[1]).resolve(strict=True), sys.argv[2])
