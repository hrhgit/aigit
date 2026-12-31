"""Compare two versions of .aigit/warm in a disposable APFS image (see warm-cost.md)."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import resource
import shutil
import subprocess
import sys
import time


RUST = ['cargo', 'test', '--locked', '-p', 'aigit-disk', '--test', 'all',
        'version::plugin_version_text_and_json_match_spec']
GO = ['./aigit-plus/aigit-logs']
KIT = 'github.com/hrhgit/aigit/aigit-plus/aigit-go-kit'


def cpu():
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return used.ru_utime + used.ru_stime


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def run(root, label, commands, expected=0):
    free = shutil.disk_usage(root).free
    before = cpu()
    start = time.monotonic()
    children = []
    for i, (cwd, argv) in enumerate(commands):
        with (root / f'worker-{i}.log').open('wb') as log:
            children.append(subprocess.Popen(['sh', '.aigit/warm', *argv], cwd=cwd,
                                             stdout=log, stderr=log))
    status = [p.wait() for p in children]
    result = dict(case=label, wall=time.monotonic() - start, cpu=cpu() - before,
                  bytes=free - shutil.disk_usage(root).free, status=status)
    for i in range(len(children)):
        for line in (root / f'worker-{i}.log').read_text().splitlines():
            name, _, value = line.removeprefix('aigit warm: ').partition('=')
            if name in ('wait_ns', 'verify_ns', 'copy_ns'):
                result.setdefault(name, []).append(int(value))
    print(json.dumps(result), flush=True)
    if status != [expected] * len(children):
        raise RuntimeError(result)
    return result


def go(output, version):
    return ['go', 'build', '-ldflags', f'-X {KIT}.Version={version}', '-o', output, *GO]


@contextmanager
def scripts(root, side):
    # Same worktrees and target directories, independent result stores.
    cache = root / 'src/.git/aigit-build-cache/v1'
    saved = root / ('cache-' + side)
    previous = root / 'previous'
    if previous.exists():
        raise ValueError('unfinished trial in this image')
    for workspace in ('src', 'other'):
        for script in ('warm', 'warm-rustc', 'warm.py'):
            shutil.copy2(root / side / script, root / workspace / '.aigit' / script)
    if cache.exists():
        cache.rename(previous)
    try:
        if saved.exists():
            saved.rename(cache)
        yield
    finally:
        if cache.exists():
            cache.rename(saved)
        if previous.exists():
            previous.rename(cache)


def direct(root, version):
    reference = root / 'reference'
    reference.unlink(missing_ok=True)
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', *go(reference, version)[2:]],
                   cwd=root / 'src', check=True)
    return digest(reference)


def four(root, side, version, changed=False):
    outputs = [root / f'logs-{i}' for i in range(4)]
    commands = [(root / ws, go(output, version))
                for ws, output in zip(('src', 'other') * 2, outputs, strict=True)]
    for output in outputs:
        output.unlink(missing_ok=True)
    if changed:
        # Finish all package compilation first to isolate the link decision.
        reference = direct(root, version)
        run(root, side + '-changed', commands)
    else:
        run(root, side + '-go-four', commands)
        reference = direct(root, version)
    if {digest(path) for path in outputs} != {reference}:
        raise AssertionError('concurrent builds differ from Go')
    if not changed:
        outputs[0].unlink()
        run(root, side + '-go-hit', commands[:1])
        if digest(outputs[0]) != reference:
            raise AssertionError('Go restore differs')


def compare(root, rounds):
    src = root / 'src'
    source = src / 'aigit-plus/aigit-disk/tests/version.rs'
    original = source.read_bytes()
    os.environ['AIGIT_WARM_TRACE'] = '1'
    for side in ('old', 'new'):
        with scripts(root, side):
            source.touch()
            run(root, side + '-prepare', [(src, RUST)])
    try:
        for index in range(rounds):
            for side in (('old', 'new') if index % 2 == 0 else ('new', 'old')):
                with scripts(root, side):
                    four(root, side, f'trial{index}')
                    source.write_bytes(original + f'\n// revision {index}\n'.encode())
                    run(root, side + '-rust-edit', [(src, RUST)])
                    source.write_bytes(original)
                    run(root, side + '-rust-return', [(src, RUST)])
        with scripts(root, 'new'):
            changed = original.replace(b'assert_eq!(name, "aigit-disk");',
                                       b'assert_eq!(name, "aigit-risk");')
            source.write_bytes(changed)
            run(root, 'broken', [(src, RUST)], 101)
            source.write_bytes(original)
            run(root, 'recovered', [(src, RUST)])
    finally:
        if source.read_bytes() != original:
            source.write_bytes(original)


def changed_library(root, rounds):
    files = [root / ws / 'aigit-plus/aigit-go-kit/app.go' for ws in ('src', 'other')]
    original = files[0].read_bytes()
    if files[1].read_bytes() != original:
        raise ValueError('use matching exports')
    try:
        for n in range(rounds):
            data = original.replace(b'Version = "unknown"', f'Version = "build0{n}"'.encode())
            if data == original:
                raise ValueError('missing edit site')
            for file in files:
                file.write_bytes(data)
            for side in (('old', 'new') if n % 2 else ('new', 'old')):
                with scripts(root, side):
                    four(root, side, 'trial0', changed=True)
    finally:
        for file in files:
            file.write_bytes(original)


if __name__ == '__main__':
    image = Path(sys.argv[1]).resolve()
    if not image.is_mount() or not (image / 'new/warm.py').is_file():
        raise ValueError('expected a dedicated trial volume with old and new scripts')
    count = int(sys.argv[2])
    compare(image, count)
    changed_library(image, count)
    for ws in ('src', 'other'):
        for script in ('warm', 'warm-rustc', 'warm.py'):
            shutil.copy2(image / 'new' / script, image / ws / '.aigit' / script)
