"""Mac idle gate. Run from the checkout, outside the test queue while waiting.

Only other jobs, builds and tests invalidate a run. The desktop, parent
sessions, power and VM observations are retained for each comparison.
"""

import ctypes
import json
import os
import re
import shutil
import subprocess
import time
from collections import Counter
from datetime import datetime

import psutil


WAIT_SECONDS = 10 * 60
BUILD_TOOLS = {'cargo', 'rustc', 'rustdoc', 'cargo-nextest', 'nextest', 'clang', 'clang++',
               'cc', 'c++', 'ld', 'ld64', 'ld-classic', 'ld.lld', 'ld64.lld', 'rust-lld',
               'lld', 'ld-prime', 'collect2', 'link', 'libtool', 'dsymutil', 'swiftc', 'swift-frontend'}
TEST_TOOLS = {'pytest', 'py.test', 'xctest', 'ctest', 'testrunner', 'testhost', 'jest', 'vitest'}
LIBPROC = ctypes.CDLL('/usr/lib/libproc.dylib')


def check_disk():
    directory = os.environ.get('TMPDIR', '/tmp')
    free = shutil.disk_usage(directory).free
    if free < 40 * 1024 ** 3:
        raise SystemExit(f'insufficient space: {free} bytes')
    return free


def output(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.DEVNULL)


def number(text, key):
    return int(re.search(r'(?m)^\s*' + key + r'\s*[:=]?\s*(\d+)', text)[1])


def io_bytes(pid):
    # Darwin rusage_info_v2: uuid, 16 uint64 fields, disk read and write bytes.
    info = (ctypes.c_uint64 * 20)()
    if LIBPROC.proc_pid_rusage(pid, 2, ctypes.byref(info)) == 0:
        return info[10], info[18], info[19]
    return None


def members(parents, roots):
    found = set(roots)
    while True:
        children = {p for p, parent in parents.items() if parent in found} - found
        if not children:
            return found
        found.update(children)


def processes():
    table = {}
    for line in output('ps', '-Aww', '-o', 'pid=,ppid=,%cpu=,rss=,comm=').splitlines():
        pid, parent, cpu, rss, path = line.split(None, 4)
        table[int(pid)] = int(parent), float(cpu), int(rss), path.strip()
    return table


def machine(reasons):
    if "'AC Power'" not in output('pmset', '-g', 'batt'):
        reasons.add('battery')
    if number(output('pmset', '-g'), 'lowpowermode'):
        reasons.add('low-power')
    thermal = output('pmset', '-g', 'therm')
    for key, normal in [('CPU_Speed_Limit', 100), ('CPU_Scheduler_Limit', 100),
                        ('CPU_Available_CPUs', psutil.cpu_count())]:
        if key in thermal and number(thermal, key) < normal:
            reasons.add('thermal')
    if number(output('tmutil', 'status'), 'Running'):
        reasons.add('backup')
    vm = output('vm_stat')
    return (number(vm, 'Swapins'), number(vm, 'Swapouts'),
            int(output('sysctl', '-n', 'kern.memorystatus_vm_pressure_level')))


def clock():
    return datetime.now().astimezone().isoformat(timespec='seconds')


class Probe:
    def __init__(self):
        parents = [p for p in psutil.Process().parents() if p.pid > 1]
        self.session = {p.pid for p in parents}
        self.own_jobs = {p.pid for p in parents if p.name() == 'aigit-test'}
        self.last = None
        self.usage = Counter()
        self.writes = Counter()

    def sample(self):
        reasons = set()
        notes = set()
        jobs = json.loads(output('aigit', 'test', 'jobs', '--json'))
        if not jobs['ok']:
            raise ValueError('jobs unavailable')
        for job in jobs['jobs']:
            if job['pid'] not in self.own_jobs:
                reasons.add('queue-' + job['state'])
        swap_in, swap_out, pressure = machine(notes)
        table = processes()
        parents = {p: row[0] for p, row in table.items()}
        excluded = members(parents, {os.getpid()})
        cpu = session_cpu = session_kib = read = write = missing = 0
        now = time.monotonic()
        previous = self.last[1] if self.last else {}
        volumes = {}
        for pid, (_, usage, rss, path) in table.items():
            if pid in excluded or pid == 0:
                continue
            name = os.path.basename(path)
            cpu += usage
            self.usage[pid, name] += usage
            if pid in self.session:
                session_cpu += usage
                session_kib += rss
            if name in BUILD_TOOLS:
                reasons.add('build-' + name)
            if (name in TEST_TOOLS or re.search(r'-[0-9a-f]{16}$', name)
                    or '/deps/' in path or name.endswith(('.test', '.xctest'))):
                reasons.add('test')
            if name.startswith(('mds', 'mdworker', 'mdimport', 'Spotlight')) and usage >= 1:
                notes.add('index')
            volume = io_bytes(pid)
            if volume is None:
                missing += 1
                continue
            birth, r, w = volume
            volumes[pid, birth] = r, w
            if self.last:
                old_r, old_w = previous.get((pid, birth), (0, 0))
                read += max(0, r - old_r)
                write += max(0, w - old_w)
                self.writes[pid, name] += max(0, w - old_w)
        dt = now - self.last[0] if self.last else 0
        self.last = now, volumes
        return dict(at=clock(), reasons=sorted(reasons), notes=sorted(notes), cpu=round(cpu, 2),
                    session=round(session_cpu, 2), session_kib=session_kib, missing=missing,
                    read=read, write=write, dt=dt, pressure=pressure, swap_in=swap_in, swap_out=swap_out)


def wait_idle(probe):
    start = time.monotonic()
    previous = None
    while time.monotonic() - start < WAIT_SECONDS:
        row = probe.sample()
        if not row['reasons']:
            return row
        if row['reasons'] != previous:
            print('busy', row['at'], row['reasons'], flush=True)
            previous = row['reasons']
        time.sleep(1)
    raise SystemExit('busy for ten minutes, check messages before continuing')


def summary(rows):
    dt = sum(r['dt'] for r in rows)
    return dict(n=len(rows), cpu=round(sum(r['cpu'] for r in rows) / len(rows), 2),
                peak_cpu=max(r['cpu'] for r in rows), peak_session=max(r['session'] for r in rows),
                mbps=round(sum(r['read'] + r['write'] for r in rows) / 1e6 / dt, 3),
                missing=max(r['missing'] for r in rows), pressure=sorted({r['pressure'] for r in rows}),
                notes=sorted({s for r in rows for s in r['notes']}),
                swap=[rows[-1][k] - rows[0][k] for k in ('swap_in', 'swap_out')])


if __name__ == '__main__':
    print('free bytes', check_disk(), flush=True)
    probe = Probe()
    print('baseline', wait_idle(probe), flush=True)
    start = time.monotonic()
    rows = []
    for i in range(60):
        time.sleep(max(0, start + i + 1 - time.monotonic()))
        rows.append(probe.sample())
    print('background', summary(rows), 'conflicts', Counter(s for r in rows for s in r['reasons']))
    print('top cpu', [(key, round(value / 61, 2)) for key, value in probe.usage.most_common(5)])
    print('top writes (bytes)', probe.writes.most_common(5))
