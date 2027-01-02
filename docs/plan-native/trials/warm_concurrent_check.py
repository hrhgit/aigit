"""Run from the disposable src checkout after warm_cost_check.py (see warm-cost.md)."""

import fcntl
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

from warm_cost_check import digest, go, run


def observe_python(folder):
    # Check that Go was actually invoked with its tool hook. Both the shell
    # and native clients can satisfy a link without launching Python.
    os.environ['TRIAL_GO'] = shutil.which('go')
    driver = folder / 'go'
    driver.write_text(r'''#!/bin/sh
printf '%s\n' "$1" >> "$0.calls"
if [ "$1" = build ] && [ "$2" = -toolexec ]; then
    printf '%s\n' "$3" >> "$0.tools"
fi
if [ "$1" = build ] && [ -f "$0.fail" ]; then
    mv "$0.fail" "$0.failed" && exit 27
fi
exec "$TRIAL_GO" "$@"
''')
    driver.chmod(0o755)
    python = folder / 'python3'
    python.write_text(f"""#!{sys.executable} -SB
import fcntl, json, os, runpy, sys
from pathlib import Path


def observe(event, args):
    if event == 'open' and args[0] and args[0] == os.getenv('TRIAL_LIBRARY'):
        with open(__file__ + '.reads', 'a') as log:
            print(args[0], file=log)
    if event == 'fcntl.flock' and args[1] == fcntl.LOCK_EX and 'TRIAL_WAIT' in os.environ:
        Path(os.environ.pop('TRIAL_WAIT')).write_text('waiting')
    if event in ('subprocess.Popen', 'os.exec'):
        tool = Path(os.fsdecode(args[0])).name
        if tool in ('link', 'compile'):
            with open(__file__ + '.' + tool + 's', 'a') as log:
                print(json.dumps(args[1]), file=log)


if sys.argv[1] != '-SB' or not sys.argv[2].endswith(('warm_go.py', 'warm_rust.py')):
    os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
sys.argv = sys.argv[2:]
sys.path.insert(0, str(Path(sys.argv[0]).resolve().parent))
if sys.argv[0].endswith('warm_go.py'):
    with open(__file__ + '.helpers', 'a') as log:
        print(Path(sys.argv[1]).name, file=log)
sys.addaudithook(observe)
runpy.run_path(sys.argv[0], run_name='__main__')
""")
    python.chmod(0o755)


def observe(folder):
    observe_python(folder)
    os.environ['TRIAL_RUSTC'] = shutil.which('rustc')
    wrapper = folder / 'rustc'
    wrapper.write_text(r'''#!/bin/sh
# tool revision 0
printf '%s\n' "$1" >> "$0.calls"
exec "$TRIAL_RUSTC" "$@"
''')
    wrapper.chmod(0o755)
    os.environ['PATH'] = str(folder) + os.pathsep + os.environ['PATH']


def identical_outputs(folder, warm):
    # Reuse physical blocks only after the compiler has written its private
    # output. Preserve its new permissions and timestamp. Never trust a name.
    store = folder / 'native-outputs'
    path = folder / 'library.a'
    payload = b'object header' * 128
    path.write_bytes(payload)
    warm['share_output'](store, path)
    saved = store / digest(path) / 'data'
    for mode in [0o644, 0o755]:
        path.write_bytes(payload)
        path.chmod(mode)
        before = path.stat()
        warm['share_output'](store, path)
        now = path.stat()
        if now.st_ino == before.st_ino or now.st_mtime_ns != before.st_mtime_ns or before.st_mode != now.st_mode:
            raise AssertionError('missing clone or different metadata')
        if path.read_bytes() != payload or saved.read_bytes() != payload:
            raise AssertionError('different object bytes')
    damage(saved)
    warm['share_output'](store, path)
    if path.read_bytes() != payload or saved.read_bytes() != payload:
        raise AssertionError('corrupt object reused')
    path.write_bytes(b'other bytes')
    warm['share_output'](store, path)
    if path.read_bytes() != b'other bytes' or saved.read_bytes() != payload:
        raise AssertionError('shared object was overwritten')


def resized_programs(folder, warm):
    # Compare the actual file with a separately computed block-by-block edit.
    old = folder / 'template'
    output = folder / 'different-size'
    old.touch()
    block = old.stat().st_blksize
    initial = b'a' * (2 * block + 57)
    old.write_bytes(initial)
    for data in [initial[:block + 1], initial + bytes(block) + b'b', b'x' + initial[1:]]:
        output.write_bytes(data)
        output.chmod(0o751)
        adjusted = initial[:len(data)].ljust(len(data), b'\0')
        expected = sum(len(data[i:i+block]) for i in range(0, len(data), block)
                       if data[i:i+block] != adjusted[i:i+block])
        warm['copy_output'](old, folder / 'clone')
        changed, checksum = warm['update_blocks'](output, folder / 'clone', output.stat())
        if changed != expected or checksum != digest(output) or (folder / 'clone').read_bytes() != data:
            raise AssertionError('wrote the wrong blocks')
        (folder / 'clone').unlink()
        _, checksum = warm['share_blocks'](old, output)
        if output.read_bytes() != data or old.read_bytes() != initial or checksum != digest(output):
            raise AssertionError('sharing changed the output or its template')
        if output.stat().st_mode & 0o777 != 0o751:
            raise AssertionError('lost executable permissions')


def damage(entry):
    stat = entry.stat()
    with entry.open('r+b') as stream:
        byte = stream.read(1)[0]
        stream.seek(0)
        stream.write(bytes([byte ^ 1]))
    os.utime(entry, ns=(stat.st_atime_ns, stat.st_mtime_ns))


def rust(folder, cache):
    source = folder / "input with 'quote.rs"
    original = '#[test] fn value() { assert_eq!(1, 1); }\n'
    source.write_text(original)
    command = ['.aigit/warm-rustc', 'rustc', '--crate-name', 'probe', '--test',
               '--emit=dep-info,link', '-C', 'extra-filename=-turn', '--out-dir', folder, source]
    # Enter directly so Cargo's target lock cannot hide duplicate builds.
    children = [subprocess.Popen(command) for _ in range(4)]
    if [p.wait() for p in children] != [0] * 4:
        raise AssertionError('concurrent compilation failed')
    calls = (folder / 'rustc.calls').read_text().splitlines()
    if calls.count('--crate-name') != 1:
        raise AssertionError(calls)
    program = folder / 'probe-turn'
    subprocess.run([program], check=True)
    reference = digest(program)
    inspect = dict(os.environ, TRIAL_LIBRARY=str(source))
    reads = folder / 'python3.reads'
    reads.write_text('')
    subprocess.run(command, check=True, env=inspect)
    if reads.stat().st_size:
        raise AssertionError('reread unchanged Rust source')
    before = source.stat()
    source.write_text(original.replace('1, 1', '1, 2'))
    os.utime(source, ns=(before.st_atime_ns, before.st_mtime_ns))
    subprocess.run(command, check=True, env=inspect)
    if reads.read_text().splitlines() != [str(source)]:
        raise AssertionError('source edit should require one read')
    reads.write_text('')
    if subprocess.run([program]).returncode != 101:
        raise AssertionError('missed equal-size edit')
    source.write_text(original)
    subprocess.run(command, check=True)
    if digest(program) != reference:
        raise AssertionError('restore differs')
    entry = next(p for p in (cache / 'rust').glob('*/*/program') if digest(p) == reference)
    damage(entry)
    subprocess.run(command, check=True)
    subprocess.run([program], check=True)
    if digest(program) != reference:
        raise AssertionError('rebuild differs')
    calls = (folder / 'rustc.calls').read_text().splitlines().count('--crate-name')
    program.unlink()
    subprocess.run(command, check=True)
    if digest(program) != reference or (folder / 'rustc.calls').read_text().splitlines().count('--crate-name') != calls:
        raise AssertionError('repaired Rust entry did not hit')
    # A new tool may report the same version string at the same path.
    compiler = folder / 'rustc'
    before = compiler.stat()
    compiler.write_bytes(compiler.read_bytes().replace(b'tool revision 0', b'tool revision 1'))
    os.utime(compiler, ns=(before.st_atime_ns, before.st_mtime_ns))
    for _ in range(2):
        subprocess.run(command, check=True)
    if (folder / 'rustc.calls').read_text().splitlines().count('--crate-name') != calls + 1:
        raise AssertionError('replacing the compiler should invalidate the previous result once')


def library_edit(folder):
    # Changing an input library must invalidate a stored test,
    # even when the pathname, length and modification time do not change.
    library = folder / 'libinput.rlib'
    source = folder / 'lib.rs'
    first = folder / 'first.rlib'
    for n, path in ((1, first), (2, library)):
        source.write_text(f'pub fn value() -> usize {{ {n} }}\n')
        subprocess.run(['rustc', '--crate-name', 'input', '--crate-type', 'lib',
                        source, '-o', path], check=True)
    changed = library.read_bytes()
    if len(changed) != first.stat().st_size or changed == first.read_bytes():
        raise AssertionError('expected distinct equal-size libraries')
    library.write_bytes(first.read_bytes())
    source.write_text('#[test] fn check() { assert_eq!(input::value(), 1); }\n')
    command = ['.aigit/warm-rustc', 'rustc', '--crate-name', 'dependency', '--test',
               '--emit=dep-info,link', '-C', 'extra-filename=-case', '--out-dir', folder,
               '--extern', f'input={library}', source]
    binary = folder / 'dependency-case'
    inspect = dict(os.environ, TRIAL_LIBRARY=str(library))
    subprocess.run(command, check=True, env=inspect)
    subprocess.run([binary], check=True)
    second = command.copy()
    second[second.index('dependency')] = 'another'
    subprocess.run(second, check=True, env=inspect)
    subprocess.run([folder / 'another-case'], check=True)
    if (folder / 'python3.reads').read_text().splitlines() != [str(library)]:
        raise AssertionError('reread unchanged library for another test')
    stat = library.stat()
    library.write_bytes(changed)
    os.utime(library, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    subprocess.run(command, check=True)
    if subprocess.run([binary]).returncode != 101:
        raise AssertionError('missed library edit')
    first.replace(library)
    subprocess.run(command, check=True)
    subprocess.run([binary], check=True)


def golang(root, folder, cache, warm):
    version = folder.name
    commands = [(root / ws, go(folder / f'output-{i}', version))
                for i, ws in enumerate(('src', 'other') * 2)]
    run(root, 'concurrent', commands)
    calls = (folder / 'go.calls').read_text().splitlines()
    links = (folder / 'python3.links').read_text().splitlines()
    if calls != ['build'] * 4 or len(links) != 1:
        raise AssertionError((calls, links))
    native = go(folder / 'direct-go', version)
    subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false', *native[2:]],
                   check=True)
    reference = digest(native[-2])
    if {digest(args[-2]) for _, args in commands} != {reference}:
        raise AssertionError('different Go executables')
    build_id, = [arg for arg in json.loads(links[0]) if arg.startswith('-buildid=')]
    entry = cache / 'go-link' / warm['key'](build_id) / 'program'
    if not entry.is_file():
        raise AssertionError('did not save the result of the link step')
    damage(entry)
    output = commands[0][1][-2]
    output.unlink()
    run(root, 'corrupt', commands[:1])
    if digest(output) != reference:
        raise AssertionError('corrupt executable returned')
    output.unlink()
    helpers = folder / 'python3.helpers'
    helpers.write_text('')
    run(root, 'repaired', commands[:1])
    if digest(output) != reference or len((folder / 'python3.links').read_text().splitlines()) != 2:
        raise AssertionError('repaired Go entry did not hit')
    if 'link' in helpers.read_text().splitlines() or len((folder / 'go.tools').read_text().splitlines()) != 6:
        raise AssertionError('Go did not take the verified fast path')
    (folder / 'go.fail').touch()
    retry = [(root / 'other', go(folder / 'retry', version + 'retry'))]
    run(root, 'first failure', retry, 27)
    run(root, 'retry', retry)


def cold_start(root, folder):
    # A real package compilation failure must propagate. It must neither
    # start a linker nor leave a result for the next invocation to pick up.
    source = root / 'src/aigit-plus/aigit-logs/main.go'
    original = source.read_bytes()
    env = dict(os.environ, GOCACHE=str(folder / 'empty-cache'))
    output = folder / 'first-go'
    command = go(output, folder.name + '-cold')
    calls = folder / 'go.calls'
    links = folder / 'python3.links'
    calls.write_text('')
    links.write_text('')
    try:
        source.write_bytes(original + b'\nconst probe = INVALID_FIRST_BUILD\n')
        result = subprocess.run(['sh', '.aigit/warm', *command], env=env, capture_output=True)
        if not result.returncode or b'INVALID_FIRST_BUILD' not in result.stderr:
            raise AssertionError(('wrong Go error', result.stderr[-500:]))
        if output.exists() or links.stat().st_size or calls.read_text().splitlines() != ['list']:
            raise AssertionError(('repeated failed compilation', calls.read_text()))
    finally:
        source.write_bytes(original)
    subprocess.run(['sh', '.aigit/warm', *command], env=env, check=True)
    reference = go(folder / 'first-go-native', folder.name + '-cold')
    subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                    *reference[2:]], check=True)
    if digest(output) != digest(reference[-2]) or len(links.read_text().splitlines()) != 1:
        raise AssertionError('wrong build after cold failure')


def go_packages(root, folder, cache):
    # Change a previously cached package in both trees. The go tool must
    # still inspect each checkout. Count the real compilers behind -toolexec.
    files = [root / ws / 'aigit-plus/aigit-go-kit/app.go' for ws in ('src', 'other')]
    original = files[0].read_bytes()
    if files[1].read_bytes() != original:
        raise ValueError('use matching exports')
    replacement = f'Version = "{folder.name}"'.encode()
    changed = original.replace(b'Version = buildinfo.Version', replacement)
    if changed == original:
        raise ValueError('missing package edit site')
    calls = folder / 'python3.compiles'
    calls.write_text('')
    commands = [(root / ws, go(folder / f'package-{i}', 'package'))
                for i, ws in enumerate(('src', 'other') * 2)]
    try:
        for file in files:
            file.write_bytes(changed)
        run(root, 'changed packages', commands)
        compiles = [json.loads(line) for line in calls.read_text().splitlines()]
        packages = [args[args.index('-p') + 1] for args in compiles]
        if sorted(packages) != ['github.com/hrhgit/aigit/aigit-plus/aigit-go-kit', 'main']:
            raise AssertionError(packages)
        if any((cache / 'go-compile').glob('*/archive')):
            raise AssertionError('kept an extra copy of a Go package after its last user')
        native = go(folder / 'control', 'package')
        env = dict(os.environ, GOCACHE=str(folder / 'control-cache'))
        subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                        *native[2:]], env=env, check=True)
        if {digest(args[-2]) for _, args in commands} != {digest(native[-2])}:
            raise AssertionError('package builds differ from a clean Go build')
    finally:
        for file in files:
            file.write_bytes(original)


def wait_for_owner(root, folder, cache, warm):
    # Change one checkout while waiting to start Go. Once Go has resolved its
    # inputs, distinct archives must not wait for the same link lock.
    version = folder.name + 'change'
    command = go(folder / 'waiter', version)
    cold = folder / 'empty'
    ready = folder / 'go.ready'
    os.mkfifo(ready)
    other = root / 'other'
    source = other / 'aigit-plus/aigit-logs/main.go'
    original = source.read_bytes()
    changed = original.replace(b'kit.Start("aigit-logs"', b'kit.Start("aigit-LOgs"')
    if changed == original:
        raise ValueError('missing edit site')
    try:
        with warm['turn'](cache / 'go-start' / warm['key'](str(cold))):
            env = dict(os.environ, TRIAL_WAIT=str(ready), GOCACHE=str(cold))
            child = subprocess.Popen(['sh', '.aigit/warm', *command], cwd=other, env=env)
            if ready.read_text() != 'waiting':
                raise AssertionError('Go did not wait for the cold cache')
            native = go(folder / 'original', version)
            subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                            *native[2:]], cwd=root / 'src', check=True)
            cold.symlink_to(root / 'go')
            source.write_bytes(changed)
        if child.wait():
            raise AssertionError('waiting build failed')
        direct = go(folder / 'changed', version)
        subprocess.run([os.environ['TRIAL_GO'], 'build', '-trimpath', '-buildvcs=false',
                        *direct[2:]], cwd=other, check=True)
        if digest(command[-2]) != digest(direct[-2]) or digest(native[-2]) == digest(direct[-2]):
            raise AssertionError('wrong worktree after waiting')
        previous = go(folder / 'previous', version)
        link = json.loads((folder / 'python3.links').read_text().splitlines()[-1])
        build_id, = [arg for arg in link if arg.startswith('-buildid=')]
        identity = cache / 'go-link' / warm['key'](build_id)
        with warm['turn'](identity):
            with (cache / 'rust' / identity.with_suffix('.lock').name).open('ab') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            run(root, 'original tree', [(root / 'src', previous)])
        if digest(previous[-2]) != digest(native[-2]):
            raise AssertionError('original tree differs')
    finally:
        source.write_bytes(original)


if __name__ == '__main__':
    src = Path.cwd()
    volume = src.parent
    sys.path.insert(0, str(src / '.aigit'))
    warm = runpy.run_path('.aigit/warm.py')
    store = warm['cache_root']('rust').parent
    if not volume.is_mount() or not store.resolve().is_relative_to(volume):
        raise ValueError('expected a Git checkout in a disposable image')
    with tempfile.TemporaryDirectory(dir=volume) as name:
        scratch = Path(name)
        observe(scratch)
        identical_outputs(scratch, warm)
        resized_programs(scratch, warm)
        rust(scratch, store)
        library_edit(scratch)
        golang(volume, scratch, store, warm)
        cold_start(volume, scratch)
        go_packages(volume, scratch, store)
        wait_for_owner(volume, scratch, store, warm)
