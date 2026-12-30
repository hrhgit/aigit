"""Measure one queued comparison at a time in a private git archive."""

import ctypes
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter

from mac_idle import LIBPROC, Probe, check_disk, summary, wait_idle


MIB = 1024 ** 2


def environment(target):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('AIGIT_', 'GIT_')) and k not in (
               'MAKEFLAGS', 'CARGO_MAKEFLAGS', 'MFLAGS', 'CARGO_BUILD_JOBS',
               'CARGO_BUILD_TARGET_DIR', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER')}
    env['CARGO_TARGET_DIR'] = str(target)
    return env


class Tree:
    def __init__(self):
        self.rss = 0
        self.max_rustc = 0
        self.peaks = {'rustc': Counter(), 'ld': Counter()}
        self.names = {}
        self.buf = (ctypes.c_int * 32)()
        self.info = (ctypes.c_uint64 * 20)()
        self.samples = 0

    def sample(self, roots):
        stack = list(roots)
        total = compiling = 0
        while stack:
            pid = stack.pop()
            if LIBPROC.proc_pid_rusage(pid, 2, ctypes.byref(self.info)):
                continue
            rss = self.info[8]
            total += rss
            key = pid, self.info[10]
            if key not in self.names:
                name = ctypes.create_string_buffer(256)
                LIBPROC.proc_name(pid, name, len(name))
                self.names[key] = name.value.decode(errors='replace')
            name = self.names[key]
            if name in ('ld', 'ld64', 'ld-prime', 'ld-classic', 'rust-lld', 'ld64.lld'):
                name = 'ld'
            if name in self.peaks:
                compiling += name == 'rustc'
                self.peaks[name][key] = max(self.peaks[name][key], rss)
            while True:
                n = LIBPROC.proc_listchildpids(pid, self.buf, ctypes.sizeof(self.buf))
                if n < len(self.buf):
                    stack.extend(self.buf[:max(0, n)])
                    break
                self.buf = (ctypes.c_int * (len(self.buf) * 2))()
        self.rss = max(self.rss, total)
        self.max_rustc = max(self.max_rustc, compiling)
        self.samples += 1

    def report(self):
        peaks = {k: sorted(round(v / MIB, 2) for v in values.values())
                 for k, values in self.peaks.items()}
        return dict(tree=round(self.rss / MIB, 2), concurrent=self.max_rustc,
                    samples=self.samples, **peaks)


class Trial:
    def __init__(self, root, label, index):
        self.root = root
        self.label = label
        self.index = index
        self.probe = Probe()
        self.tree = Tree()
        self.running = set()
        self.rows = []
        self.stopped = threading.Event()
        self.busy = set()
        self.error = None

    def observe(self):
        try:
            next_check = time.monotonic() + 1
            while not self.stopped.wait(next_check - time.monotonic()):
                row = self.probe.sample()
                self.rows.append(row)
                self.busy.update(row['reasons'])
                next_check += 1
        except BaseException as exc:
            self.error = exc

    def track_memory(self):
        try:
            while not self.stopped.is_set():
                tick = time.monotonic()
                self.tree.sample(self.running.copy())
                self.stopped.wait(tick + .01 - time.monotonic())
        except BaseException as exc:
            self.error = exc

    def spawn(self, args, cwd, env, out):
        proc = subprocess.Popen(args, cwd=cwd, env=env, stdout=out,
                                stderr=subprocess.STDOUT, process_group=0)
        self.running.add(proc.pid)
        return proc

    def wait(self, proc):
        while True:
            pid, status, usage = os.wait4(proc.pid, os.WNOHANG)
            if pid:
                self.running.discard(pid)
                proc.returncode = os.waitstatus_to_exitcode(status)
                return usage.ru_utime + usage.ru_stime
            if self.busy or self.error:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait()
                self.running.discard(proc.pid)
                raise InterruptedError
            time.sleep(.003)

    def run(self, action):
        wait_idle(self.probe)
        time.sleep(1)
        before = wait_idle(self.probe)
        self.rows.append(before)
        sampler = threading.Thread(target=self.observe)
        monitor = threading.Thread(target=self.track_memory)
        sampler.start()
        monitor.start()
        outcome = {}
        try:
            outcome = action(self)
        except InterruptedError:
            if not self.busy and not self.error:
                raise
        finally:
            self.stopped.set()
            sampler.join()
            monitor.join()
            for pid in self.running:
                try:
                    os.killpg(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            if self.error:
                raise self.error
        after = self.probe.sample()
        self.rows.append(after)
        self.busy.update(after['reasons'])
        result = dict(label=self.label, index=self.index, conflicts=sorted(self.busy),
                      before=before, after=after, bg=summary(self.rows),
                      gaps=max(row['dt'] for row in self.rows[1:]))
        if not self.busy:
            result.update(self.tree.report(), **outcome)
        with (self.root / 'measurements.jsonl').open('a') as file:
            file.write(json.dumps(result) + '\n')
        print(self.label, self.index, after['at'], self.busy or 'OK', outcome,
              'RSS', result.get('tree'), 'rustc/ld',
              [(len(a), max(a, default=0)) for a in (result.get('rustc', []), result.get('ld', []))],
              'CPU/IO', result['bg']['cpu'], result['bg']['mbps'], flush=True)
        return None if self.busy else result


def archive(root):
    return [json.loads(line) for line in (root / 'measurements.jsonl').read_text().splitlines()]


def build(trial, target, jobs, args=()):
    command = ['cargo', 'test', '--workspace', '--no-run', '--locked', '--offline',
               '--message-format=json', '-j', str(jobs), *args]
    log = target / 'cargo.log'
    with log.open('w') as out:
        start = time.monotonic()
        proc = trial.spawn(command, trial.root / 'tree', environment(target), out)
        cpu = trial.wait(proc)
        wall = time.monotonic() - start
    if proc.returncode and not trial.busy:
        print(log.read_text()[-1800:])
        raise RuntimeError('build failed')
    artifacts = [json.loads(line) for line in log.read_text().splitlines() if line.startswith('{')]
    built = sum(r['reason'] == 'compiler-artifact' and not r['fresh'] for r in artifacts)
    return dict(wall=round(wall, 3), seconds=round(cpu, 3), built=built)


def memory(root, index, jobs):
    source = root / 'tree/aigit-plus/aigit-logs/src/main.rs'
    original = (root / 'logs-main.rs').read_text()
    changed = original.replace('按时间查看各插件记下的报错、警告和决定', '按时间查看各插件记录的报错、警告和决定')
    assert changed != original
    while True:
        source.write_text(original)
        with tempfile.TemporaryDirectory(dir=root) as folder:
            target = Path(folder)
            cold = Trial(root, f'full-{jobs}', index)
            if not cold.run(lambda trial: build(trial, target, jobs)):
                continue
            source.write_text(changed)
            warm = Trial(root, f'edit-{jobs}', index)
            if not warm.run(lambda trial: build(trial, target, jobs)):
                continue
            if index == 0 and jobs == 8:
                target.rename(root / 'ready')
            break
    source.write_text(original)


if __name__ == '__main__':
    check_disk()
    root = Path(sys.argv[1]).resolve(strict=True)
    backup = root / 'logs-main.rs'
    if not backup.exists():
        shutil.copyfile(root / 'tree/aigit-plus/aigit-logs/src/main.rs', backup)
    for item in sys.argv[2:]:
        index, jobs = map(int, item.split('-'))
        memory(root, index, jobs)
