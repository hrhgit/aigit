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
import tempfile
import time


RUST = ['cargo', 'test', '--locked', '-p', 'aigit-disk', '--test', 'all',
        'version::plugin_version_text_and_json_match_spec']
GO = ['./aigit-plus/aigit-logs']
KIT = 'github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo'


def cpu():
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return used.ru_utime + used.ru_stime


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def run(root, label, commands, expected=0, *, driver=True):
    free = shutil.disk_usage(root).free
    before = cpu()
    start = time.monotonic()
    children = []
    prefix = ['sh', '.aigit/warm'] if driver else []
    for i, (cwd, argv) in enumerate(commands):
        with (root / f'worker-{i}.log').open('wb') as log:
            children.append(subprocess.Popen([*prefix, *argv], cwd=cwd,
                                             stdout=log, stderr=log))
    status = [p.wait() for p in children]
    result = dict(case=label, wall=time.monotonic() - start, cpu=cpu() - before,
                  bytes=free - shutil.disk_usage(root).free, status=status)
    for i in range(len(children)):
        for line in (root / f'worker-{i}.log').read_text().splitlines():
            name, _, value = line.removeprefix('aigit warm: ').partition('=')
            if name in ('wait_ns', 'verify_ns', 'copy_ns', 'shared_bytes'):
                result.setdefault(name, []).append(int(value))
            if name == 'changed_bytes':
                changed, total = value.split(' total_bytes=')
                result.setdefault('blocks', []).append([int(changed), int(total)])
    print(json.dumps(result), flush=True)
    if status != [expected] * len(children):
        for i, code in enumerate(status):
            if code != expected:
                print((root / f'worker-{i}.log').read_text(errors='replace')[-1600:], file=sys.stderr)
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
    install_scripts(root, side)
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


def install_scripts(root, side):
    for workspace in ('src', 'other'):
        for script in (root / side).glob('warm*'):
            shutil.copy2(script, root / workspace / '.aigit' / script.name)


def direct(root, version):
    reference = root / 'reference'
    reference.unlink(missing_ok=True)
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', *go(reference, version)[2:]],
                   cwd=root / 'src', check=True)
    return digest(reference)


def four(root, side, version, changed=False, reference=None):
    outputs = [root / f'logs-{i}' for i in range(4)]
    commands = [(root / ws, go(output, version))
                for ws, output in zip(('src', 'other') * 2, outputs, strict=True)]
    for output in outputs:
        output.unlink(missing_ok=True)
    packages = reference is not None
    if packages:
        run(root, side, commands)
    elif changed:
        # Finish all package compilation first to isolate the link decision.
        reference = direct(root, version)
        run(root, side + '-changed', commands)
    else:
        run(root, side + '-go-four', commands)
        reference = direct(root, version)
    if {digest(path) for path in outputs} != {reference}:
        raise AssertionError('concurrent builds differ from Go')
    if not changed and not packages:
        outputs[0].unlink()
        run(root, side + '-go-hit', commands[:1])
        if digest(outputs[0]) != reference:
            raise AssertionError('Go restore differs')


def compare(root, rounds):
    src = root / 'src'
    source = src / 'aigit-plus/aigit-disk/tests/version.rs'
    original = source.read_bytes()
    assertion = b'assert_eq!(name, "aigit-disk");'
    if original.count(assertion) != 1:
        raise ValueError('missing assertion to change')
    os.environ['AIGIT_WARM_TRACE'] = '1'
    # Each version owns a separate Cargo target, including its own compiler
    # probes and incremental state. Prepare both from empty targets.
    with tempfile.TemporaryDirectory(dir=root) as name:
        target = Path(name)
        try:
            compare_rounds(root, rounds, source, original, assertion, target)
        finally:
            if source.read_bytes() != original:
                source.write_bytes(original)
            os.environ.pop('CARGO_TARGET_DIR', None)


def compare_rounds(root, rounds, source, original, assertion, target):
    src = root / 'src'
    direct(root, 'prepare')
    for side in ('old', 'new'):
        os.environ['CARGO_TARGET_DIR'] = str(target / side)
        with scripts(root, side):
            run(root, side + '-prepare', [(src, RUST)])
    for index in range(rounds):
        for side in (('old', 'new') if index % 2 == 0 else ('new', 'old')):
            os.environ['CARGO_TARGET_DIR'] = str(target / side)
            with scripts(root, side):
                four(root, side, f'trial{index}')
                source.write_bytes(original + f'\n// revision {index}\n'.encode())
                run(root, side + '-rust-edit', [(src, RUST)])
                # Give each round a unique failing assertion. Check it actually ran.
                wrong = f'aigit-risk-{index}'
                source.write_bytes(original.replace(assertion, f'assert_eq!(name, "{wrong}");'.encode()))
                run(root, side + '-rust-assert', [(src, RUST)], 101)
                if wrong not in (root / 'worker-0.log').read_text():
                    raise AssertionError('wrong failed assertion')
                source.write_bytes(original)
                run(root, side + '-rust-return', [(src, RUST)])


def changed_library(root, rounds):
    files = [root / ws / 'aigit-plus/aigit-go-kit/app.go' for ws in ('src', 'other')]
    original = files[0].read_bytes()
    if files[1].read_bytes() != original:
        raise ValueError('use matching exports')
    try:
        for n in range(rounds):
            data = original.replace(b'Version = buildinfo.Version', f'Version = "build0{n}"'.encode())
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


def package_builds(root, rounds):
    # Both package caches start empty, then keep their own previous revision.
    # A third cache supplies the reference without warming either subject.
    files = [root / ws / 'aigit-plus/aigit-go-kit/app.go' for ws in ('src', 'other')]
    original = files[0].read_bytes()
    if files[1].read_bytes() != original:
        raise ValueError('use matching exports')
    prior = os.environ['GOCACHE']
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name:
        try:
            for n in range(rounds + 1):
                data = original.replace(b'Version = buildinfo.Version', f'Version = "change{n}"'.encode())
                if data == original:
                    raise ValueError('missing edit site')
                for file in files:
                    file.write_bytes(data)
                os.environ['GOCACHE'] = prior
                reference = direct(root, 'package')
                label = '-packages' if n else '-cold'
                for side in (('new', 'old') if n % 2 else ('old', 'new')):
                    os.environ['GOCACHE'] = str(Path(name) / side)
                    with scripts(root, side):
                        four(root, side + label, 'package', reference=reference)
        finally:
            os.environ['GOCACHE'] = prior
            for file in files:
                file.write_bytes(original)


if __name__ == '__main__':
    image = Path(sys.argv[1]).resolve()
    if not image.is_mount() or not (image / 'new/warm.py').is_file():
        raise ValueError('expected a dedicated trial volume with old and new scripts')
    count = int(sys.argv[2])
    if sys.argv[3:] == ['--packages']:
        package_builds(image, count)
    else:
        compare(image, count)
        changed_library(image, count)
    install_scripts(image, 'new')
