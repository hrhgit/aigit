"""Common measurements for the retrospective split experiments, macOS, Python 3.12+."""

from contextlib import contextmanager
import io
import json
import os
import resource
import subprocess
import tarfile
import time

from minimum_impact import BASE, MAC, SHARED


def git(*args):
    return subprocess.check_output(['git', *args])


def history():
    log = git('log', '--first-parent', '--reverse', '--no-renames', '--format=@@%H',
              '--name-only', BASE + '..' + MAC)
    result = {}
    for section in log.decode().split('@@')[1:]:
        commit, *paths = section.strip().splitlines()
        result[commit] = tuple(filter(None, paths))
    return result


def merge():
    request = dict(protocol=2, op='merge', base=BASE, tree=MAC, theirs=SHARED)
    reply = json.loads(subprocess.check_output(['aigit', 'request', '--stream'],
                                              input=json.dumps(request) + '\n', text=True))
    assert reply['ok'], reply
    return reply['tree'], set(reply['conflicts'])


def extract(revision, folder, *paths):
    data = git('archive', '--format=tar', revision, '--', *paths)
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        archive.extractall(folder, filter='data')


def clean_env():
    discard = ('GIT_', 'AIGIT_', 'CARGO_TARGET_', 'RUSTC_WRAPPER', 'RUSTFLAGS')
    return {k: v for k, v in os.environ.items() if not k.startswith(discard)}


def cpu():
    total = 0.0
    for scope in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN):
        usage = resource.getrusage(scope)
        total += usage.ru_utime + usage.ru_stime
    return total


@contextmanager
def measure(out, label):
    start, before = time.perf_counter(), cpu()
    yield
    out[label] = [round((time.perf_counter() - start) * 1000, 3), round((cpu() - before) * 1000, 3)]


def emit(**record):
    print(json.dumps(record, sort_keys=True), flush=True)


def report_cost(rows, label):
    times = [row[label] for row in rows if label in row]
    return dict(calls=len(times), wall_ms=round(sum(t[0] for t in times), 2),
                cpu_ms=round(sum(t[1] for t in times), 2))


def choices(paths, mask):
    return {path for i, path in enumerate(paths) if mask & (1 << i)}
