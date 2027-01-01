"""Exercise the cleanup contract through the Mac Rust and Go build drivers."""

from concurrent.futures import ThreadPoolExecutor
import errno
import fcntl
import json
import os
from pathlib import Path
import resource
import shutil
import subprocess
import sys
import tempfile
import time


SIGNATURE = 'Signature: 8a477f597d28d172789f06886806bc55'


def metadata(tag, lock, hits):
    signature, line = tag.read_text().splitlines()
    data = json.loads(line)
    assert signature == SIGNATURE and data['version'] == 1
    assert data['lock'] == lock and data['hits'] == hits, (tag, data, hits)
    return data['cost_ns']


def setup(tree):
    tools = tree / '.aigit'
    tools.mkdir()
    for script in (Path(__file__).resolve().parents[3] / '.aigit').glob('warm*'):
        shutil.copy2(script, tools)
    for name in list(os.environ):
        if name.startswith(('GIT_', 'AIGIT_WARM_', 'CARGO_TARGET_', 'RUSTC_WRAPPER')):
            del os.environ[name]
    (tree / 'tmp').mkdir()
    os.environ.update(TMPDIR=str(tree / 'tmp'), GOCACHE=str(tree / 'go-cache'),
                      GOMODCACHE=str(tree / 'go-mod'), GOENV='off', AIGIT_WARM_TRACE='1')
    subprocess.run(['git', 'init', '-q'], cwd=tree, check=True)
    (tree / 'go.mod').write_text('module github.com/hrhgit/aigit\n\ngo 1.24\n')
    (tree / 'app').mkdir()
    (tree / 'app/main.go').write_text('package main\nfunc main() { println("ok") }\n')
    (tree / 'Cargo.toml').write_text('''[package]
name = "probe"
edition = "2021"
version = "0.1.0"
[profile.dev]
debug = "line-tables-only"
''')
    (tree / 'src').mkdir()
    (tree / 'src/lib.rs').write_text('pub fn number() -> usize { 42 }\n')
    (tree / 'src/main.rs').write_text('fn main() { println!("{}", probe::number()); }\n')


def compile_go(tree, cache, mode):
    # A reader can still verify a published program during an unrelated
    # writer's turn. The first compiler need not be running any longer.
    command = ['sh', '.aigit/warm', 'go', 'build', '-o', 'program', './app']
    subprocess.run(command, cwd=tree, check=True)
    entry, = (cache / 'go-link').glob('*/program')
    tag = entry.with_name('CACHEDIR.TAG')
    # First publication, then one shell hit. The native client starts with
    # that same result and increments the count on its own first use.
    initial = 0 if mode == 'shell' else 2
    assert metadata(tag, 'self', initial) > 0
    reference = (tree / 'program').read_bytes()
    with entry.parent.with_suffix('.lock').open('rb') as writer:
        fcntl.flock(writer, fcntl.LOCK_EX)
        (tree / 'program').unlink()
        subprocess.run(command, cwd=tree, check=True)
        assert (tree / 'program').read_bytes() == reference
    assert metadata(tag, 'self', initial + 1) > 0
    if mode == 'native':
        # Only a complete, verified old entry may acquire a deletion marker.
        tag.unlink()
        extra = entry.with_name('not-a-build-output')
        extra.write_text('keep')
        for unexpected in (True, False):
            (tree / 'program').unlink()
            subprocess.run(command, cwd=tree, check=True)
            assert (tree / 'program').read_bytes() == reference
            if unexpected:
                assert not tag.exists() and extra.read_text() == 'keep'
                extra.unlink()
            else:
                assert metadata(tag, 'self', 1) is None
        assert not list((cache / 'go-compile').rglob('CACHEDIR.TAG'))
        # A failed digest check must not authorize recursively deleting a
        # mixed directory while repairing it. Remove the extra file and retry.
        entry.write_bytes(b'broken')
        extra.write_text('keep')
        for mixed in (True, False):
            (tree / 'program').unlink()
            subprocess.run(command, cwd=tree, check=True)
            assert (tree / 'program').read_bytes() == reference
            if mixed:
                assert extra.read_text() == 'keep' and entry.read_bytes() == b'broken'
                extra.unlink()
            else:
                assert entry.stat().st_size > len(b'broken') and metadata(tag, 'self', 0) > 0


def compile_rust(tree, cache):
    command = ['sh', '.aigit/warm', 'cargo', 'build', '--offline', '-p', 'probe']
    for n in range(2):
        subprocess.run(command, cwd=tree, check=True)
        assert subprocess.check_output([tree / 'target/debug/probe']) == b'42\n'
        tags = list((cache / 'rust').rglob('CACHEDIR.TAG'))
        assert len(tags) == 3 and sum(t.parent.parent.name == 'links' for t in tags) == 1, tags
        for tag in tags:
            assert metadata(tag, 'group', n) > 0
        assert not list((cache / 'rust-client').rglob('CACHEDIR.TAG'))
        shutil.rmtree(tree / 'target')
    # A missing shared link invalidates just that hit. Restore it by building
    # once and verify the program itself, independent of the wrapper trace.
    shared, = (tag.parent for tag in tags if tag.parent.parent.name == 'links')
    shutil.rmtree(shared)
    subprocess.run(command, cwd=tree, check=True)
    assert subprocess.check_output([tree / 'target/debug/probe']) == b'42\n'
    assert metadata(shared / 'CACHEDIR.TAG', 'group', 0) > 0


def reader_counts(tree, cache):
    sys.path.insert(0, str(tree / '.aigit'))
    import warm

    identifier = '-buildid=trial/foo/bar/trial'
    directory = cache / 'go-link' / warm.key(identifier)
    tag = directory / 'CACHEDIR.TAG'
    files = {'program': tree / 'program'}
    client, = (cache / 'rust-client').glob('*/*/program')
    env = dict(os.environ, AIGIT_WARM_COMMON=str(tree / '.git'), AIGIT_WARM_WORKSPACE=str(tree))

    def restore(i):
        hook = [client, 'go-build'] if i % 2 else ['sh', '.aigit/warm-go']
        target = tree / f'copy-{i}'
        subprocess.run([*hook, 'bin/link', '-o', target, identifier], env=env, cwd=tree, check=True)
        assert target.read_bytes() == files['program'].read_bytes()

    with warm.turn(directory):
        warm.publish(directory, files, None, lock='self', cost_ns=123)
        with ThreadPoolExecutor(max_workers=4) as pool:
            list(pool.map(restore, range(12)))
        assert metadata(tag, 'self', 12) == 123
        old = directory.lstat()
        warm.publish(directory, files, None, lock='self', cost_ns=456)
        warm.record_hit(directory, {'program', 'checksum'}, 'self', old)
        assert metadata(tag, 'self', 0) == 456


def no_space(tree, cache):
    # The tool's result must reach its caller even when there is no credit
    # to keep a copy. A later build can use a newly measured balance.
    subprocess.run(['git', 'config', 'aigit-disk.maxProjectSize', '32m'], cwd=tree, check=True)
    state = tree / '.git/aigit/disk'
    state.mkdir(parents=True)
    for name in ['build-budget.lock', 'build-debit.lock']:
        (state / name).touch()
    budget = state / 'build-budget.json'
    # Adding a marker to an existing entry saves no compiler work. Even
    # repeated hits without credit should not ask the cleaner for space.
    import warm
    budget.write_text(json.dumps(dict(version=1, limit=32 << 20, remaining=0)))
    old = cache / 'go-link' / warm.key('-buildid=trial/foo/bar/trial')
    (old / 'CACHEDIR.TAG').unlink()
    for _ in range(2):
        warm.record_hit(old, {'program', 'checksum'}, 'self')
        try:
            warm.publish(cache / 'native' / warm.key('data'), {'data': tree / 'program'}, {},
                         lock='self', cost_ns=0)
        except OSError as error:
            assert error.errno == errno.ENOSPC
        else:
            raise AssertionError('native copy bypassed a zero balance')
    assert not (old / 'CACHEDIR.TAG').exists() and 'request' not in json.loads(budget.read_bytes())
    (tree / 'app/main.go').write_text('package main\nfunc main() { println("new") }\n')
    original = set((cache / 'go-link').glob('*/CACHEDIR.TAG'))
    for remaining in (0, 32 << 20):
        budget.write_text(json.dumps(dict(version=1, limit=32 << 20, remaining=remaining)))
        (tree / 'program').unlink()
        subprocess.run(['sh', '.aigit/warm', 'go', 'build', '-o', 'program', './app'],
                       cwd=tree, check=True)
        assert subprocess.check_output([tree / 'program'], stderr=subprocess.STDOUT) == b'new\n'
        added = set((cache / 'go-link').glob('*/CACHEDIR.TAG')) - original
        assert len(added) == int(bool(remaining))
        after = json.loads(budget.read_bytes())['remaining']
        assert (0 < after < remaining) if remaining else after == 0


def mixed_cleanup(tree, cache, disk):
    def run(*args):
        return subprocess.run(args, cwd=tree, check=True, stdout=subprocess.PIPE).stdout

    def measure(label, *args):
        started = time.monotonic()
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        output = run(*args)
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        elapsed = time.monotonic() - started
        cpu = after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
        print(json.dumps(dict(label=label, wall=elapsed, cpu=cpu)), flush=True)
        return output

    def build(phase):
        measure(phase + '-rust', 'sh', '.aigit/warm', 'cargo', 'build', '--offline', '-p', 'probe')
        assert run(tree / 'target/debug/probe') == b'42\n'
        shutil.rmtree(tree / 'target')
        measure(phase + '-go', 'sh', '.aigit/warm', 'go', 'build', '-o', 'program', './app')
        program = tree / 'program'
        assert subprocess.check_output([program], stderr=subprocess.STDOUT) == b'ok\n'
        program.unlink()

    build('initial')
    run('git', 'config', 'aigit-disk.idle', '0')
    run('git', 'config', 'aigit-disk.minFree', '0%')
    limit = 'aigit-disk.maxProjectSize'
    run('git', 'config', limit, '1g')
    original = json.loads(run(disk, 'clean', '-n', '--json'))
    assert len(original['kept']) == 4 and not original['cleaned'], original
    total = original['project']['bytes']
    for item in original['kept']:
        path = Path(item['path'])
        tag = json.loads((path / 'CACHEDIR.TAG').read_text().splitlines()[1])
        print(json.dumps(dict(key=str(path.relative_to(cache)), bytes=item['bytes'], **tag)))
    run('git', 'config', limit, str(total - 65536))
    plan = json.loads(measure('preview', disk, 'clean', '-n', '--json'))
    assert plan['cleaned'] and all(Path(row['path']).is_dir() for row in plan['cleaned'])
    result = json.loads(measure('clean', disk, 'clean', '--json'))
    assert result['cleaned'] == plan['cleaned'] and not result['tight'] and not result['failed']
    removed = [Path(row['path']) for row in result['cleaned']]
    assert all(not path.exists() for path in removed)
    print(json.dumps(dict(total=total, removed=[str(p.relative_to(cache)) for p in removed],
                          freed=result['freed'], project=result['project'])))
    # Allow the missing results to be published again and check which ones
    # were rebuilt by reading the actual new generations, not the trace.
    run('git', 'config', limit, '1g')
    run(disk, 'clean', '--json')
    build('after-clean')
    assert all(metadata(p / 'CACHEDIR.TAG', 'self' if p.parent.name == 'go-link' else 'group', 0)
               for p in removed)
    build('retained')
    assert all(json.loads(p.read_text().splitlines()[1])['hits'] >= 1
               for p in cache.rglob('CACHEDIR.TAG'))
    print('mixed cleanup passed')


def main(parent, disk):
    if sys.platform != 'darwin' or not any(p.is_mount() and p.parent != p
                                            for p in (parent, *parent.parents)):
        raise ValueError('run in an isolated APFS image')
    with tempfile.TemporaryDirectory(dir=parent) as name:
        tree = Path(name)
        setup(tree)
        cache = tree / '.git/aigit-build-cache/v1'
        if disk is not None:
            return mixed_cleanup(tree, cache, disk)
        compile_go(tree, cache, 'shell')
        (tree / 'program').unlink()
        compile_rust(tree, cache)
        compile_go(tree, cache, 'native')
        reader_counts(tree, cache)
        no_space(tree, cache)
        print('warm cleanup checks passed')


if __name__ == '__main__':
    main(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else None)
