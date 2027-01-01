"""Compare disk binaries on the same isolated repository. Requires a separate volume."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import resource
import statistics
import subprocess
import tempfile
import time

TAG = b'Signature: 8a477f597d28d172789f06886806bc55\n'


def usage(path):
    stack = [path]
    project = files = directories = entries = 0
    seen = set()
    while stack:
        current = stack.pop()
        directories += 1
        project += current.lstat().st_blocks * 512
        with os.scandir(current) as children:
            for child in children:
                if child.is_dir(follow_symlinks=False):
                    stack.append(Path(child.path))
                    continue
                entries += 1
                stat = child.stat(follow_symlinks=False)
                if stat.st_nlink > 1:
                    key = stat.st_dev, stat.st_ino
                    if key in seen:
                        continue
                    seen.add(key)
                charge = stat.st_blocks * 512
                project += charge
                files += charge
    return project, files, directories, entries


def create(root, env, shape, groups, per_dir):
    def git(*args):
        subprocess.run(['git', *args], check=True, cwd=root, env=env)

    git('init', '-q', '-b', 'main')
    git('config', 'user.name', 'Cleanup test')
    git('config', 'user.email', 'cleanup@example.org')
    git('config', 'aigit-disk.minFree', '0%')
    git('config', 'aigit-disk.maxProjectSize', '4G')
    git('config', 'aigit-disk.idle', '0')
    (root / '.gitignore').write_text('target/\n')
    (root / 'main').write_bytes(b'a' * 8193)
    git('add', '.')
    git('commit', '-qm', 'sample')
    subprocess.run([env['AIGIT_EXE'], 'init', '--json'], check=True,
                   cwd=root, env=env, stdout=subprocess.DEVNULL)
    center = root / '.git/aigit'
    sample = center / 'sample'
    sample.mkdir()
    cache = sample / 'results'
    cache.mkdir()
    (cache / 'CACHEDIR.TAG').write_bytes(TAG)
    target = root / 'target'
    target.mkdir()
    (target / 'CACHEDIR.TAG').write_bytes(TAG)
    (target / 'work').write_bytes(b'p' * 65537)
    os.link(root / 'main', sample / 'link-1')
    os.link(root / 'main', cache / 'link-2')
    os.link(target / 'work', cache / 'link-3')
    os.symlink('results', sample / 'alias')
    os.symlink('missing', sample / 'broken')
    for idx in range(groups):
        parent = sample
        if shape == 'cache' or (shape == 'mixed' and idx % 4 == 0):
            parent = cache
        elif shape in ('worktree', 'blocks'):
            parent = target
        path = parent / f'folder-{idx:04d}'
        path.mkdir()
        for number in range(per_dir):
            (path / f'item-{number:06d}').write_bytes(b'x' * (1 + number % 96))
        os.link(path / 'item-000000', sample / f'link-{idx:04d}')
    if shape == 'blocks':
        (target / 'CACHEDIR.TAG').unlink()
        rules = root / '.aigit/files/cache'
        rules.parent.mkdir(parents=True, exist_ok=True)
        rules.write_text('/target/folder-*/\n')
    return center


def check_private(root, args, caches):
    target = root / 'target'
    if args.shape == 'blocks':
        paths = [target / f'folder-{i:04d}' for i in range(args.groups)]
    else:
        paths = [target]
    work = {Path(c['path']): c for c in caches if Path(c['path']).is_relative_to(target)}
    assert set(work) == set(paths), list(work)
    for path in paths:
        expected = None
        if args.private == 'hit':
            if path == target:
                expected = 'target/folder-0000/item-000000'
            elif path.name.endswith('2'):
                expected = f'target/{path.name}/item-000000'
        cache = work[path]
        assert cache.get('private_example') == expected, cache
        assert cache['reason'] == ('private' if expected else 'space_ok'), cache


def count_checks(root, env, binary):
    with tempfile.TemporaryDirectory(dir=env['TMPDIR']) as tmp:
        trace = Path(tmp) / 'git.jsonl'
        timed(binary, 'preview', root, dict(env, GIT_TRACE2_EVENT=str(trace)))
        with trace.open() as src:
            events = (json.loads(line) for line in src)
            return sum(e.get('event') == 'cmd_name' and e.get('name') == 'check-ignore'
                       for e in events)


def timed(binary, action, root, env):
    def cpu():
        stats = resource.getrusage(resource.RUSAGE_CHILDREN)
        return stats.ru_utime + stats.ru_stime

    args = {
        'du': ['du', '--json'],
        'preview': ['clean', '-n', '--json'],
        'auto': ['sweep'],
    }[action]
    start_cpu = cpu()
    start = time.monotonic()
    output = subprocess.check_output([binary, *args], cwd=root, env=env)
    wall = time.monotonic() - start
    cost = cpu() - start_cpu
    if action == 'auto':
        assert not output, output
        state = root / '.git/aigit/disk'
        last = json.loads((state / 'sweep.log').read_text().splitlines()[-1])
        assert (last['status'], last['cleaned'], last['failed']) == ('done', 0, 0), last
        data = json.loads((state / 'state.json').read_text())
        return cost, wall, (last['kept'], data['project_bytes'])
    data = json.loads(output)
    if action == 'du':
        for volume in data['filesystems']:
            volume.pop('free')
    return cost, wall, data


def run(args, root):
    env = dict(
        PATH=os.environ['PATH'],
        AIGIT_EXE=str(args.aigit.resolve()),
        GIT_CONFIG_NOSYSTEM='1',
        GIT_CONFIG_GLOBAL=os.devnull,
        AIGIT_NO_RUNNER='1',
        TMPDIR=str(args.volume.resolve()),
    )
    binaries = [p.resolve() for p in args.binaries]
    hashes = [hashlib.sha256(binary.read_bytes()).hexdigest() for binary in binaries]
    assert len(set(hashes)) == len(binaries), 'expected distinct executables'
    print('sha256', dict(zip(map(str, binaries), hashes)), flush=True)
    center = create(root, env, args.shape, args.groups, args.files)
    if args.private:
        rules = root / '.aigit/files/private'
        rules.parent.mkdir(parents=True, exist_ok=True)
        hit = 'target/folder-*2/item-000000' if args.shape == 'blocks' else 'target/**/item-000000'
        rules.write_text(hit + '\n' if args.private == 'hit' else '*.key\n')
        print('check-ignore', [count_checks(root, env, binary) for binary in binaries], flush=True)
    for command in ('preview', 'du', 'auto'):
        for binary in binaries:
            _, _, reference = timed(binary, command, root, env)
        total, _, _, _ = usage(root)
        _, center_size, dirs, files = usage(center)
        print(command, dict(project=total, center=center_size, dirs=dirs, files=files), flush=True)
        if command == 'auto':
            assert reference[1] == total, reference
        else:
            assert reference['project']['bytes'] == total, reference['project']
            if command == 'du':
                assert reference['center']['bytes'] == center_size, reference['center']['bytes']
            if args.private:
                caches = reference['dirs'][0]['caches'] if command == 'du' else reference['kept']
                check_private(root, args, caches)
        results = [[] for binary in binaries]
        for start in range(args.pairs):
            order = [(start + i) % len(binaries) for i in range(len(binaries))]
            for i in order + order[::-1]:
                if command == 'auto':
                    # The log grows every time. Give each run the same initial allocation.
                    (center / 'disk/sweep.log').write_bytes(b'{}\n')
                cost, wall, report = timed(binaries[i], command, root, env)
                assert report == reference, (binaries[i], command, report, reference)
                results[i].append((cost, wall))
        summary = [
            [round(statistics.median(series), 6) for series in zip(*rows)]
            for rows in results
        ]
        print('medians', summary, flush=True)
        print(json.dumps(results), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('volume', type=Path)
    parser.add_argument('aigit', type=Path)
    parser.add_argument('binaries', type=Path, nargs='+')
    parser.add_argument('--groups', type=int, default=192)
    parser.add_argument('--files', type=int, default=512)
    parser.add_argument('--pairs', type=int, default=3)
    parser.add_argument('--shape', choices=['center', 'cache', 'mixed', 'worktree', 'blocks'], default='mixed')
    parser.add_argument('--private', choices=['hit', 'miss'])
    args = parser.parse_args()
    if not args.volume.is_mount():
        parser.error('volume must be the mount point of the test image')
    if min(args.groups, args.files, args.pairs) < 1 or len(args.binaries) < 2:
        parser.error('provide two or more binaries and positive sample sizes')
    if args.private and args.shape not in ('worktree', 'blocks'):
        parser.error('use --shape worktree or blocks for private rules')
    with tempfile.TemporaryDirectory(dir=args.volume.resolve()) as tmp:
        run(args, Path(tmp))
