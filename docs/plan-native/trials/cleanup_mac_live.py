"""Run old and new Mac cleanup on the same isolated project, with no process watching."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time

from cleanup_incremental import Trial, allocated, cpu, history, synthetic, usage
from cleanup_scan import create


class Live(Trial):
    def __init__(self, args, base):
        super().__init__(args, base)
        self.previous = args.reference.resolve()
        self.state = self.center / 'disk'
        self.book = self.state / 'usage.json'
        self.log = self.state / 'sweep.log'
        self.number = 0

    def timed(self, binary, action):
        if action == 'sweep':
            self.log.write_bytes(b'{}\n')
        command = [binary] + (['sweep'] if action == 'sweep' else ['clean', '-n', '--json'])
        start, used = time.monotonic(), cpu()
        output = subprocess.check_output(command, cwd=self.repo, env=self.env)
        wall, process = round((time.monotonic() - start) * 1e6), round((cpu() - used) * 1e6)
        if action == 'sweep':
            log = json.loads(self.log.read_text().splitlines()[-1])
            assert (log['status'], log['cleaned'], log['failed']) == ('done', 0, 0), log
            project = json.loads((self.state / 'state.json').read_text())['project_bytes']
            remaining = json.loads((self.state / 'build-budget.json').read_text())['remaining']
            assert remaining == 4 * 1024 ** 3 - project
            return wall, process, project, log['kept'], log.get('scan')
        data = json.loads(output)
        assert data['ok'] and not data['cleaned'] and not data['failed']
        return wall, process, data['project']['bytes'], data['kept'], data['project'].get('scan')

    def measure(self, kind, rebuild=False, **extra):
        if kind == 'cold':
            # Initialize the existing budget, state and log before timing either version.
            subprocess.run([self.previous, 'sweep'], cwd=self.repo, env=self.env, check=True)
        if rebuild:
            self.book.unlink()
        old_first = self.number % 2 == 0
        self.number += 1
        for action in ['preview', 'sweep']:
            previous = allocated(self.book)
            raw = self.book.read_bytes() if self.book.exists() else None
            if old_first:
                old = self.timed(self.previous, action)
            new = self.timed(self.binary, action)
            if not old_first:
                old = self.timed(self.previous, action)
            wall, process, project, kept, scan = new
            assert kept == old[3] and scan and not scan.get('error'), (kept, old[3], scan)
            assert scan['published'] == (action == 'sweep')
            assert scan['corrected'] + scan['reused'] == scan['verified']
            if action == 'preview':
                assert (self.book.read_bytes() if self.book.exists() else None) == raw
            change = allocated(self.book) - previous
            total = sum(usage(r)[0] for r in [self.repo, *self.checkouts])
            assert total == project == old[2] + (change if old_first else 0), (
                action, kind, total, project, old[2], change)
            print(json.dumps(dict(kind=kind, action=action, first=old_first, old=old[0],
                                  old_cpu=old[1], new=wall, new_cpu=process, bytes=total,
                                  book=allocated(self.book), **extra, **scan)), flush=True)
        return {'incremental': scan}


def edges(lab):
    create(lab.repo, lab.env, 'cache', 1, 4)
    diagnostic = lab.state / 'compare.json'
    folder = lab.repo / 'src/5'
    folder.mkdir(parents=True)
    key = str(folder.resolve())
    f = folder / '1'
    f.write_bytes(b'a' * 96)
    stamp = folder.stat().st_mtime_ns

    def run(*args):
        return subprocess.check_output([lab.binary, *args], cwd=lab.repo, env=lab.env)

    def reset():
        assert json.loads(run('compare', '--rebuild', '--json'))['ok']
        run('sweep')

    def row(path):
        return json.loads(path.read_bytes())['rows'][key]

    reset()
    for size in [16384, 96]:
        # Simulate a missed write by combining the previous layer with a
        # cursor recorded after the in-place write. No live project is used.
        old = row(lab.book)
        assert old == row(diagnostic)
        f.write_bytes(b'b' * size)
        assert folder.stat().st_mtime_ns == stamp
        reset()
        current = row(lab.book)
        assert current == row(diagnostic) and current['unique'] == allocated(f)
        delta = current['unique'] - old['unique']
        assert abs(delta) == 12288
        for path in [lab.book, diagnostic]:
            book = json.loads(path.read_bytes())
            book['rows'][key] = old
            path.write_bytes(json.dumps(book, separators=(',', ':')).encode())
        saved, original = diagnostic.read_bytes(), lab.book.read_bytes()
        p = subprocess.run([lab.binary, 'compare', '--json'], cwd=lab.repo,
                           env=lab.env, stdout=subprocess.PIPE)
        result = json.loads(p.stdout)
        assert p.returncode == 1 and not result['ok'], result
        difference = result['difference']
        assert difference['path'] == key and difference['reported'] is False, difference
        assert result['full']['bytes'] - result['incremental']['bytes'] == delta
        for action in ['preview', 'sweep']:
            _, _, total, _, scan = lab.timed(lab.binary, action)
            assert total == usage(lab.repo)[0] and scan['corrected'] >= 1, (action, scan)
            assert scan['published'] == (action == 'sweep')
            if action == 'preview':
                assert lab.book.read_bytes() == original
            assert diagnostic.read_bytes() == saved
            print(action, 'delta', delta, 'total', total, scan)
        assert row(lab.book) == current
        assert json.loads(run('compare', '--rebuild', '--json'))['ok']

    private = lab.repo / '.aigit/files/private'
    private.parent.mkdir(parents=True, exist_ok=True)
    private.write_text('target/work\n')
    protected = [lab.repo / 'target/work', lab.repo / 'main', diagnostic, f]
    original = [path.read_bytes() for path in protected]
    cache = lab.center / 'sample/results'
    assert cache.is_dir()
    lab.git('config', 'aigit-disk.maxProjectSize', '1k')
    run('sweep')
    log = json.loads(lab.log.read_text().splitlines()[-1])
    assert (log['status'], log['cleaned'], log['failed']) == ('done', 1, 0), log
    assert log['scan']['published'] and not cache.exists()
    assert [path.read_bytes() for path in protected] == original
    remaining = json.loads((lab.state / 'build-budget.json').read_text())['remaining']
    assert remaining == 0
    print('actual deletion', log, 'remaining', remaining)


def sparse(lab):
    """Change allocated blocks without changing file length or the test directory."""
    import fcntl
    import mmap
    import os
    import struct

    create(lab.repo, lab.env, 'cache', 1, 4)
    subprocess.run([lab.previous, 'sweep'], cwd=lab.repo, env=lab.env, check=True)
    folder = lab.repo / 'src/5'
    folder.mkdir(parents=True)
    file = folder / '1'
    key = str(folder.resolve())
    diagnostic = lab.state / 'compare.json'
    extent = b'a' * 65536
    length = 8 * 1024 ** 2
    offsets = [i * 1024 ** 2 for i in range(5)]

    def row(path):
        return json.loads(path.read_bytes())['rows'][key]['unique']

    def compare(*flags):
        p = subprocess.run([lab.binary, 'compare', '--json', *flags], env=lab.env,
                           cwd=lab.repo, stdout=subprocess.PIPE)
        result = json.loads(p.stdout)
        assert p.returncode == (0 if result['ok'] else 1), result
        return result

    def check(action, offset, writer=None):
        assert file.stat().st_size == length and folder.stat().st_mtime_ns == stamp
        actual = allocated(file)
        old = row(lab.book)
        delta = actual - old
        assert delta == (-1 if action == 'punch' else 1) * len(extent), (action, delta)
        before = diagnostic.read_bytes()
        assert row(diagnostic) == old
        result = compare()
        if not result['ok']:
            diff = result['difference']
            assert diff['path'] == key and diff['reported'] is False, diff
            assert (diff['full']['unique'], diff['incremental']['unique']) == (actual, old)
            assert diagnostic.read_bytes() == before
        _, _, total, _, scan = lab.timed(lab.binary, 'sweep')
        assert row(lab.book) == actual and total == usage(lab.repo)[0] and scan['published']
        data = dict(action=action, offset=offset, delta=delta, measured=actual,
                    matched=result['ok'], corrected=scan['corrected'])
        if writer is not None:
            data['retry_open'] = compare()['ok']
            writer.close()
            data['retry_closed'] = compare()['ok']
            assert allocated(file) == actual and folder.stat().st_mtime_ns == stamp
        print(json.dumps(data), flush=True)
        if row(diagnostic) != actual:
            rebuilt = compare('--rebuild')
            assert rebuilt['ok'] and row(diagnostic) == actual

    for mode in ['close', 'held', 'map']:
        with file.open('wb') as stream:
            stream.truncate(length)
        stamp = folder.stat().st_mtime_ns
        initial = compare('--rebuild')
        assert initial['ok']
        lab.timed(lab.binary, 'sweep')
        if mode == 'map':
            with file.open('r+b', buffering=0) as stream:
                with mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_WRITE) as mm:
                    for offset in offsets:
                        mm[offset:offset + len(extent)] = extent
                        mm.flush()
                        check(mode, offset)
                for offset in offsets:
                    # Darwin sys/fcntl.h, F_PUNCHHOLE and fpunchhole_t.
                    fcntl.fcntl(stream, 99, struct.pack('IIqq', 0, 0, offset, len(extent)))
                    check('punch', offset)
        else:
            for offset in offsets:
                with file.open('r+b', buffering=0) as writer:
                    written = os.pwrite(writer.fileno(), extent, offset)
                    assert written == len(extent)
                    if mode == 'close':
                        writer.close()
                    check(mode, offset, writer if mode == 'held' else None)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('volume', type=Path)
    parser.add_argument('aigit', type=Path)
    parser.add_argument('disk', type=Path)
    parser.add_argument('reference', type=Path)
    parser.add_argument('shape', choices=['history', 'fixed', 'cache', 'mixed', 'worktrees', 'edges', 'sparse'])
    parser.add_argument('--rounds', type=int, default=6)
    args = parser.parse_args()
    if not args.volume.is_mount() or args.volume.stat().st_dev == Path.cwd().stat().st_dev:
        parser.error('use the mount point of a separate test image')
    with tempfile.TemporaryDirectory(dir=args.volume.resolve()) as tmp:
        lab = Live(args, Path(tmp))
        if args.shape == 'history':
            history(lab)
        elif args.shape == 'edges':
            edges(lab)
        elif args.shape == 'sparse':
            sparse(lab)
        else:
            synthetic(lab, args.shape, args.rounds)
