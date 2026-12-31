"""Mac test builds: cache completed link outputs. The build tool still runs."""

import sys

if __name__ == '__main__' and sys.version_info < (3, 11):
    import os
    os.execvp(sys.argv[1], sys.argv[1:])

from contextlib import contextmanager
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import time


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def key(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def cache_root(language):
    common = subprocess.check_output(
        ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'],
        stderr=subprocess.DEVNULL, text=True).rstrip('\n')
    return Path(common) / 'aigit-build-cache' / 'v1' / language


@contextmanager
def turn(identity):
    # Keep the inode after release. Replacing it can split a waiting queue.
    identity.parent.mkdir(parents=True, exist_ok=True)
    with identity.with_suffix('.lock').open('ab') as lock:
        start = time.monotonic_ns()
        waited = False
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            waited = True
            fcntl.flock(lock, fcntl.LOCK_EX)
            trace(f'wait_ns={time.monotonic_ns() - start}')
        yield waited


def copy_program(source, destination):
    # clonefile preserves permissions and gives each caller independent writes.
    start = time.monotonic_ns()
    if ctypes.CDLL(None).clonefile(os.fsencode(source), os.fsencode(destination), 0):
        shutil.copy2(source, destination)
    trace(f'copy_ns={time.monotonic_ns() - start}')


def publish(directory, binary, record):
    directory.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=directory.parent) as name:
        pending = Path(name)
        copy_program(binary, pending / 'program')
        record['digest'] = digest(pending / 'program')
        (pending / 'record.json').write_text(json.dumps(record))
        # Other worktrees may finish the same build concurrently.
        try:
            pending.rename(directory)
        except OSError:
            if not directory.is_dir():
                raise


def restore(directory, record, binary):
    source = directory / 'program'
    binary.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=binary.parent) as name:
        copy = Path(name) / 'program'
        copy_program(source, copy)
        if not os.access(copy, os.X_OK) or digest(copy) != record['digest']:
            raise ValueError(f'缓存中的程序已变化 {source}')
        copy.replace(binary)


CACHE_ERRORS = (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError)
RUST_ERRORS = CACHE_ERRORS + (IndexError,)


def trace(message):
    if os.getenv('AIGIT_WARM_TRACE') == '1':
        print(f'aigit warm: {message}', file=sys.stderr)


def link_id(graph):
    link, = [a for a in json.loads(graph.read_bytes()) if a['Mode'] == 'link']
    if not link['ActionID']:
        raise ValueError('missing Go link ID')
    return key([link['Package'], link['ActionID']])


def go_link(build, graph, root, output, expected=None):
    status = subprocess.call([*build[:2], '-debug-actiongraph', graph, *build[2:]])
    if not status:
        try:
            directory = root / link_id(graph)
            if expected is None or directory == expected:
                publish(directory, output, {})
                trace(f'Go saved {build[-1]}')
        except CACHE_ERRORS as error:
            trace(f'Go save: {error}')
    return status


def go_build(args):
    # One main package and a private output name from the fixture builder.
    pos = args.index('-o')
    output = Path(args[pos + 1])
    flags = ['-trimpath', '-buildvcs=false']
    build = ['go', 'build', *flags, *args[1:]]
    request = [*args[1:pos], *args[pos + 2:]]
    with tempfile.TemporaryDirectory() as scratch:
        graph = Path(scratch) / 'graph.json'
        listing = ['go', 'list', '-export', '-debug-actiongraph', graph, *flags, *request]
        try:
            root = cache_root('go')
            # A new package/flag combination has no known result. Let the first
            # build report its own ID. The marker never authorizes a cache hit.
            known = root / 'requests' / key(request)
            if not known.exists():
                with turn(known):
                    if not known.exists():
                        status = go_link(build, graph, root, output)
                        if not status:
                            try:
                                known.touch()
                            except OSError as error:
                                trace(f'Go index: {error}')
                        return status
            while True:
                start = time.monotonic_ns()
                subprocess.run(listing, stdout=subprocess.DEVNULL, check=True)
                directory = root / link_id(graph)
                trace(f'verify_ns={time.monotonic_ns() - start}')
                if directory.is_dir():
                    return go_hit(directory, output, args[-1])
                with turn(directory) as waited:
                    # Recompute after waiting, outside the lock. The sources in
                    # this worktree may have changed during another build.
                    if waited or directory.is_dir():
                        continue
                    graph.unlink()
                    return go_link(build, graph, root, output, directory)
        except CACHE_ERRORS as error:
            trace(f'Go bypass: {error}')
            return subprocess.call(build)


def go_hit(directory, output, package):
    record = json.loads((directory / 'record.json').read_bytes())
    restore(directory, record, output)
    trace(f'Go hit {package}')
    return 0


def rust_libraries(args):
    paths = set()
    for index, arg in enumerate(args):
        if arg == '--extern':
            paths.add(Path(args[index + 1].split('=', 1)[1]))
        if arg == '-L':
            folder = Path(args[index + 1].split('=', 1)[-1])
            for item in folder.iterdir():
                if item.suffix in ('.a', '.rlib', '.rmeta', '.dylib', '.so'):
                    paths.add(item)
    return paths


def rust_inputs(libraries, depfile, started, digests):
    # Include sources outside the package and environment tracked by rustc.
    dependencies = depfile.splitlines()[0].split(': ', 1)[1]
    paths = libraries.union(Path(name) for name in shlex.split(dependencies))
    variables = {}
    for line in depfile.splitlines():
        if line.startswith('# env-dep:'):
            name = line.removeprefix('# env-dep:').split('=', 1)[0]
            variables[name] = os.getenv(name)
    # Hash the large link inputs in two streams. More workers increased total
    # CPU in the Mac trial. Source-only tests don't need a thread pool.
    pending = libraries.difference(digests)
    if len(pending) > 1:
        from concurrent.futures import ThreadPoolExecutor
        ordered = sorted(pending, key=lambda path: -path.stat().st_size)
        with ThreadPoolExecutor(max_workers=2) as pool:
            digests.update(zip(ordered, pool.map(digest, ordered)))
    files = {}
    for path in paths:
        if path not in digests:
            digests[path] = digest(path)
        files[str(path)] = digests[path]
        if path.stat().st_ctime_ns > started:
            raise ValueError(f'input changed during compilation: {path}')
    return key([variables, files])


def rust_lookup(group, libraries, started, digests):
    # A single dependency list often covers many source revisions.
    seen = set()
    for entry in group.glob('*/record.json'):
        record = json.loads(entry.read_bytes())
        deps = record['depfile']
        if deps in seen:
            continue
        seen.add(deps)
        try:
            checksum = rust_inputs(libraries, deps, started, digests)
        except FileNotFoundError:
            # Removed sources can still occur in an older revision.
            continue
        directory = group / checksum
        if directory == entry.parent:
            return directory, record
        candidate = directory / 'record.json'
        if candidate.is_file():
            match = json.loads(candidate.read_bytes())
            if match['depfile'] == deps:
                return directory, match
    return None


def rust_link(group, args, binary):
    started = time.time_ns()
    depfile = binary.with_suffix('.d')
    digests = {}
    if group.is_dir():
        before = time.monotonic_ns()
        match = rust_lookup(group, rust_libraries(args), started, digests)
        trace(f'verify_ns={time.monotonic_ns() - before}')
        if match:
            directory, record = match
            restore(directory, record, binary)
            depfile.write_text(record['depfile'])
            sys.stderr.write(record['stderr'])
            trace(f'Rust hit {binary.name}')
            return 0

    result = subprocess.run(args, stderr=subprocess.PIPE, close_fds=False)
    sys.stderr.buffer.write(result.stderr)
    if result.returncode == 0:
        try:
            deps = depfile.read_text()
            checksum = rust_inputs(rust_libraries(args), deps, started, digests)
            if binary.stat().st_mtime_ns >= started:
                publish(group / checksum, binary, dict(depfile=deps, stderr=result.stderr.decode()))
                trace(f'Rust saved {binary.name}')
        except RUST_ERRORS as error:
            trace(f'Rust save: {error}')
    return result.returncode


def rust_build(args):
    if ('--emit=dep-info,link' not in args or '--out-dir' not in args
            or '--test' not in args or '-o' in args or '--target' in args):
        os.execvp(args[0], args)
    try:
        folder = Path(args[args.index('--out-dir') + 1])
        crate = args[args.index('--crate-name') + 1]
        suffix, = [a.split('=', 1)[1] for a in args if a.startswith('extra-filename=')]
        binary = folder / (crate + suffix)
        compiler = subprocess.check_output([args[0], '-Vv'], text=True, close_fds=False)
        environment = {k: os.getenv(k) for k in ('SDKROOT', 'MACOSX_DEPLOYMENT_TARGET',
                                                'DEVELOPER_DIR', 'LIBRARY_PATH', 'PATH')}
        # Keep the absolute build path in the key. Debug objects can embed it.
        group = cache_root('rust') / key([str(Path.cwd()), compiler, args, environment])
        # The exact source list becomes known only after compiling. Coordinate
        # writers to this output, then verify inputs inside the critical section.
        with turn(group):
            return rust_link(group, args, binary)
    except RUST_ERRORS as error:
        trace(f'Rust bypass: {error}')
        os.execvp(args[0], args)


if __name__ == '__main__':
    adapters = {'go': go_build, 'rust': rust_build}
    sys.exit(adapters[sys.argv[1]](sys.argv[2:]))
