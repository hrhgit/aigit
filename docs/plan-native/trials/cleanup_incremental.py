"""macOS compare trial. All writes are confined to a fresh directory on a test volume."""
import argparse
import json
import os
from pathlib import Path
import resource
import statistics
import subprocess
import tempfile
import time

from cleanup_scan import create, usage

# Main movements between consecutive sweep starts, 2027-01-01 UTC+8.
WINDOWS = [
    [], [], [], ['aca9bbf6c'], [], [], ['8781897c4'], ['fc738c42b', 'baff3d775'], [],
    ['a31cdd77c', '69d8cd9dd'], [], ['19f679161'], ['b65e6c3ea', 'c1c2fb5ee'], [],
    ['63d13d010', '17e1c9fdf', '88cdbcae3', 'a56684ea1', '0cbbb3704'],
    ['29a0e3458'], ['41b46937b'], [], ['01d6045d3', 'f0f587c45', '46e2c2e7e'],
    ['6b800d296'], [],
]


def cpu():
    s = resource.getrusage(resource.RUSAGE_CHILDREN)
    return s.ru_utime + s.ru_stime


def cost(cmd, lab):
    report = lab.base / 'time.txt'
    start = time.monotonic(), cpu()
    out = subprocess.run(['/usr/bin/time', '-l', '-o', report, *cmd],
                         cwd=lab.repo, env=lab.env, stdout=subprocess.PIPE)
    wall, used = time.monotonic() - start[0], cpu() - start[1]
    rss = next(int(s.split()[0]) for s in report.read_text().splitlines()
               if 'maximum resident set size' in s)
    data = json.loads(out.stdout)
    if out.returncode or not data['ok']:
        print('mismatch', data, flush=True)
        raise AssertionError((data.get('difference'), data.get('message')))
    return data, (round(wall * 1e6), round(used * 1e6), rss)


def allocated(path):
    return path.stat().st_blocks * 512 if path.exists() else 0


class Trial:
    def __init__(self, args, base):
        self.base = base
        self.repo = base / 'work'
        self.repo.mkdir()
        self.env = dict(HOME=str(base), PATH=os.environ['PATH'], TMPDIR=str(base),
                        AIGIT_EXE=str(args.aigit.resolve()), AIGIT_NO_RUNNER='1',
                        GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
        self.binary = args.disk.resolve()
        self.preview = [args.reference.resolve(), 'clean', '-n', '--json']
        self.center = self.repo / '.git/aigit'
        self.book = self.center / 'disk/compare.json'
        self.results = {}
        self.checkouts = []

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.repo, env=self.env).strip()

    def measure(self, kind, rebuild=False, **extra):
        prev = allocated(self.book)
        cmd = [self.binary, 'compare', '--json'] + (['--rebuild'] if rebuild else [])
        # Alternate process order too. Account for compare.json on the correct side.
        old_first = sum(map(len, self.results.values())) % 2 == 1
        if old_first:
            old, preview = cost(self.preview, self)
        data, pair = cost(cmd, self)
        if not old_first:
            old, preview = cost(self.preview, self)
        a, b = data['full'], data['incremental']
        assert a['plan'] == b['plan'] and a['bytes'] == b['bytes']
        assert a['center_bytes'] == b['center_bytes']
        assert a['files_read'] == b['files_read'] + b['files_saved']
        assert a['read'] == b['read'] + b['reused']
        total, _, dirs, files = usage(self.repo)
        for second in self.checkouts:
            extra_size, _, n_dirs, n_files = usage(second)
            total += extra_size
            dirs, files = dirs + n_dirs, files + n_files
            alias = second / 'cross'
            if alias.exists():
                assert alias.samefile(self.repo / 'left/other')
                total -= allocated(alias)
        delta = allocated(self.book) - prev
        assert total == a['bytes'] + delta, (kind, total, a['bytes'], delta)
        assert usage(self.center)[1] == a['center_bytes'] + delta
        assert a['projected_bytes'] == b['projected_bytes']
        assert old['project']['bytes'] == a['projected_bytes'] + (0 if old_first else delta)
        assert [p['path'] for p in old['cleaned']] == [
            p['path'] for p in a['plan'] if p['verdict'] == 'clean']
        assert sorted(old['kept'], key=lambda p: p['path']) == sorted(
            [{k: v for k, v in p.items() if k != 'exclusive'}
             for p in a['plan'] if p['verdict'] == 'keep'], key=lambda p: p['path'])
        assert self.book.stat().st_size == data['book_bytes']
        raw = dict(kind=kind, generation=data['generation'], first=data['full_first'],
                   reasons=[r['reason'] for r in b['rescan']], **extra)
        row = dict(total=total, dirs=dirs, files=files, read=b['read'], reused=b['reused'],
                   files_read=b['files_read'], saved=b['files_saved'], events=b['events'], alias_ids=b['alias_ids'],
                   book=data['book_bytes'], peak=allocated(self.book) + prev,
                   preview=preview[0], preview_cpu=preview[1], preview_rss=preview[2],
                   pair=pair[0], pair_cpu=pair[1], pair_rss=pair[2])
        for name, sample in [('full', a['cost']), ('inc', data['incremental_total']),
                             ('load', data['load']), ('save', data['save']),
                             ('journal', b['phases']['journal']), ('discovery', b['phases']['discovery']),
                             ('walk', a['phases']['accounting']), ('redo', b['phases']['accounting'])]:
            row[name], row[name + '_cpu'] = sample['wall_us'], sample['cpu_us']
        print('sample', json.dumps(dict(**raw, **row)), flush=True)
        self.results.setdefault(kind, []).append(row)
        return data

    def summary(self):
        for kind, rows in self.results.items():
            med = {key: statistics.median(r[key] for r in rows) for key in rows[0]}
            for key in ['full', 'inc', 'full_cpu', 'inc_cpu', 'preview', 'pair', 'pair_rss']:
                med[key + '_max'] = max(r[key] for r in rows)
                med[key + '_sum'] = sum(r[key] for r in rows)
            print('median', kind, len(rows), json.dumps(med), flush=True)


def snapshot(lab, revision, previous):
    # Only normal files occur in these versions. Import just the changed blobs
    # from the real repository. Keep Git objects, index and refs inside the image.
    entries = subprocess.check_output(['git', 'ls-tree', '-rz', revision]).split(b'\0')
    current = {}
    for entry in entries[:-1]:
        info, name = entry.split(b'\t', 1)
        mode, kind, oid = info.split()
        assert mode in [b'100644', b'100755'] and kind == b'blob'
        current[os.fsdecode(name)] = mode, oid
    for name in previous.keys() - current.keys():
        path = lab.repo / name
        path.unlink()
        while path.parent != lab.repo and not any(path.parent.iterdir()):
            path = path.parent
            path.rmdir()
    with subprocess.Popen(['git', 'cat-file', '--batch'], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as proc:
        for name, (mode, oid) in current.items():
            if previous.get(name) == (mode, oid):
                continue
            proc.stdin.write(oid + b'\n')
            proc.stdin.flush()
            key, kind, size = proc.stdout.readline().split()
            assert key == oid and kind == b'blob'
            path = lab.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(proc.stdout.read(int(size)))
            path.chmod(int(mode, 8) & 0o777)
            assert proc.stdout.read(1) == b'\n'
        proc.stdin.close()
    assert proc.returncode == 0
    lab.git('add', '-f', '-A')
    tree = subprocess.check_output(['git', 'rev-parse', revision + '^{tree}']).strip()
    assert lab.git('write-tree') == tree, revision
    lab.git('commit', '-qm', revision)
    return current


def history(lab):
    lab.git('init', '-q', '-b', 'main')
    for k, v in [('user.name', 'Replay'), ('user.email', 'trial@example.org'),
                 ('aigit-disk.maxProjectSize', '4G'), ('aigit-disk.minFree', '0%'),
                 ('gc.auto', '0')]:
        lab.git('config', k, v)
    last = snapshot(lab, '35763ba98', {})
    subprocess.run([lab.env['AIGIT_EXE'], 'init', '--json'], check=True, env=lab.env,
                   cwd=lab.repo, stdout=subprocess.DEVNULL)
    lab.measure('cold')
    for window in WINDOWS:
        for rev in window:
            last = snapshot(lab, rev, last)
        lab.measure('history', commits=len(window))


def synthetic(lab, shape, rounds):
    here = lab.repo
    per_dir = 512
    n = {'fixed': 128, 'mixed': 64, 'cache': 0, 'worktrees': 128}[shape]
    create(here, lab.env, 'cache', 128 - n, per_dir)
    if shape == 'worktrees':
        for i in range(7):
            checkout = lab.base / f'checkout-{i}'
            lab.git('worktree', 'add', '-q', '--detach', str(checkout))
            lab.checkouts.append(checkout)
    roots = [here, *lab.checkouts]
    files = []
    for i in range(n):
        d = roots[i % len(roots)] / 'src' / str(i)
        d.mkdir(parents=True)
        for j in range(per_dir):
            (d / str(j)).write_bytes(b'a' * 96)
        files.append(d / '1')
    lab.measure('cold')
    if not lab.measure('warm')['incremental']['reused']:
        raise RuntimeError('no retained history on this volume')
    for _ in range(rounds - 1):
        lab.measure('warm')
    for i in range(rounds):
        # Uncommitted edit, then an ignored simulated build output.
        size = (1 + i % 2) * 8192
        if files:
            files[i % n].write_bytes(b'b' * size)
            lab.measure('edit')
        (here / 'target/work').write_bytes(b'c' * size)
        lab.measure('build')
    if files:
        for i in range(rounds):
            for f in files:
                f.write_bytes(b'x' * (4096 + 8192 * (i % 2)))
            lab.measure('all_dirs')
    for _ in range(rounds):
        lab.measure('rebuild', rebuild=True)


def edges(lab):
    repo = lab.repo
    create(repo, lab.env, 'cache', 1, 4)
    a, b = repo / 'left', repo / 'right'
    for directory, blocks in [(a, 1), (b, 2)]:
        directory.mkdir()
        (directory / 'f').write_bytes(b'x' * (4096 * blocks))
    lab.measure('cold')
    assert lab.measure('warm')['incremental']['reused'] > 0
    # Inject equal and opposite inaccuracies while keeping root history intact.
    wrong = json.loads(lab.book.read_bytes())
    rows = wrong['rows']
    rows[str(a)]['unique'] += 4096
    rows[str(b)]['unique'] -= 4096
    original = json.dumps(wrong).encode()
    lab.book.write_bytes(original)
    proc = subprocess.run([lab.binary, 'compare', '--json'], cwd=repo,
                          env=lab.env, stdout=subprocess.PIPE)
    bad = json.loads(proc.stdout)
    assert proc.returncode == 1 and not bad['ok'] and bad['save'] is None
    assert bad['difference']['kind'] == 'directory' and bad['difference']['path'] == str(a)
    assert bad['full']['bytes'] == bad['incremental']['bytes']
    assert lab.book.read_bytes() == original
    lab.measure('recover', rebuild=True)
    wrong = json.loads(lab.book.read_bytes())
    for entry in wrong['roots'].values():
        entry['history'][0] ^= 1
    lab.book.write_text(json.dumps(wrong))
    dropped = lab.measure('wrong_history')['incremental']
    assert dropped['reused'] == 0 and dropped['rescan'][0]['reason'] == 'root_or_history_changed'
    parent_stamp = a.stat().st_mtime_ns
    subprocess.run(['sh', '-c', 'dd if=/dev/zero of=left/f bs=8192 count=8 2>/dev/null'],
                   cwd=repo, env=lab.env, check=True)
    assert a.stat().st_mtime_ns == parent_stamp
    lab.measure('external')
    alias = repo / 'target/alias'
    os.link(a / 'f', alias)
    lab.measure('hardlink')
    alias.write_bytes(b'x' * 16384)
    lab.measure('alias_write')
    alias.unlink()
    lab.measure('unlink')
    a.rename(b / 'new')
    lab.measure('rename')
    a.symlink_to(lab.base)
    lab.measure('symlink')
    a.unlink()
    a.mkdir()
    (a / 'other').write_bytes(b'z' * 16384)
    lab.measure('replacement')
    # Add a second checkout. Validate cross-root sharing by independently
    # enumerating both trees with one common set of file IDs.
    outer = lab.base / 'second'
    lab.git('worktree', 'add', '-q', '--detach', str(outer))
    lab.checkouts.append(outer)
    lab.measure('joined')
    os.link(a / 'other', outer / 'cross')
    lab.measure('cross_link')
    (outer / 'cross').write_bytes(b'p' * 65536)
    lab.measure('cross_write')
    (outer / 'cross').unlink()
    lab.git('worktree', 'remove', str(outer))
    lab.checkouts.remove(outer)
    lab.measure('removed')
    # Only the old clean path can delete. Check a real private exception.
    rules = repo / '.aigit/files/private'
    rules.parent.mkdir(parents=True, exist_ok=True)
    rules.write_text('target/work\n')
    lab.git('config', 'aigit-disk.maxProjectSize', '1k')
    data = lab.measure('tight')
    assert any(p.get('private_example') == 'target/work' for p in data['full']['plan'])
    clean = [Path(p['path']) for p in data['full']['plan'] if p['verdict'] == 'clean']
    assert clean
    book = lab.book.read_bytes()
    protected = (repo / 'target/work').read_bytes()
    free = os.statvfs(repo).f_bavail
    result, _ = cost([lab.binary, 'clean', '--json'], lab)
    assert all(not p.exists() for p in clean) and not result['failed']
    assert (repo / 'target/work').read_bytes() == protected
    assert (a / 'other').read_bytes() == b'p' * 65536 and lab.book.read_bytes() == book
    print('actual clean', len(clean), free, os.statvfs(repo).f_bavail, os.statvfs(repo).f_frsize)
    lab.measure('after_clean')


def two_volumes(lab, other_volume):
    create(lab.repo, lab.env, 'cache', 1, 2)
    with tempfile.TemporaryDirectory(dir=other_volume.resolve()) as secondary:
        other = Path(secondary) / 'other'
        lab.git('worktree', 'add', '-q', '--detach', str(other))
        lab.checkouts.append(other)
        src = other / '资料'
        src.mkdir()
        f = src / '音符'
        f.write_bytes(b'a')
        lab.measure('cold')
        warm = lab.measure('warm')['incremental']
        assert warm['reused'] > 0
        assert warm['rescan'] == [{'reason': 'no_history', 'root': str(other)}], warm['rescan']
        f.write_bytes(b'b' * 65536)
        edit = lab.measure('changed')['incremental']
        assert edit['bytes'] > warm['bytes'] and edit['rescan'] == warm['rescan']


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('volume', type=Path)
    parser.add_argument('aigit', type=Path)
    parser.add_argument('disk', type=Path)
    parser.add_argument('reference', type=Path)
    parser.add_argument('shape', choices=['history', 'fixed', 'cache', 'mixed', 'worktrees', 'edges', 'volumes'])
    parser.add_argument('--other-volume', type=Path)
    parser.add_argument('--rounds', type=int, default=6)
    args = parser.parse_args()
    if not args.volume.is_mount() or args.volume.stat().st_dev == Path.cwd().stat().st_dev:
        parser.error('use the mount point of a separate test image')
    if args.shape == 'volumes':
        if (not args.other_volume or not args.other_volume.is_mount()
                or args.other_volume.stat().st_dev in (args.volume.stat().st_dev, Path.cwd().stat().st_dev)):
            parser.error('supply a second independent test volume without event history')
    if args.rounds < 1:
        parser.error('positive round count required')
    with tempfile.TemporaryDirectory(dir=args.volume.resolve()) as tmp:
        lab = Trial(args, Path(tmp))
        if args.shape == 'history':
            history(lab)
        elif args.shape == 'volumes':
            two_volumes(lab, args.other_volume)
        elif args.shape == 'edges':
            edges(lab)
        else:
            synthetic(lab, args.shape, args.rounds)
        lab.summary()
