"""Check real Cargo inputs, full clones and recovery in a disposable Mac image."""

import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from warm_copy_check import break_version
from warm_concurrent_check import damage
from warm_cost_check import RUST, digest
from warm_registry_check import observe


DOCUMENT = ['cargo', 'test', '--locked', '-p', 'aigit-plugin-kit', '--lib',
            'git::tests::env_cleanup_lists_match_documented_single_source']
MARKER = 'PROBE_WARM_COPY'


def check(tree, args=RUST, *, broken=False, env=None):
    command = ['sh', '.aigit/warm', *args, '--', '--exact']
    result = subprocess.run(command, cwd=tree, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)
    verdict = 'FAILED' if broken else 'ok'
    if result.returncode != (101 if broken else 0) or f'test {args[-1]} ... {verdict}' not in result.stdout:
        raise AssertionError((command, result.stdout[-2000:]))
    if broken and MARKER not in result.stdout:
        raise AssertionError(('failed for the wrong reason', result.stdout[-1200:]))
    print(tree.name, args[-1], result.returncode, flush=True)


def full_clone(seed, copy):
    check(seed, DOCUMENT)
    check(seed)
    system = ctypes.CDLL(None, use_errno=True)
    if system.clonefile(os.fsencode(seed), os.fsencode(copy), 0):
        raise OSError(ctypes.get_errno(), 'clonefile')
    doc = copy / 'docs/plugins/environment.md'
    main = copy / 'aigit-plus/aigit-disk/src/main.rs'
    text, code = doc.read_text(), main.read_text()
    doc.write_text(text.replace('GIT_PREFIX', MARKER))
    main.write_text(break_version(code))
    check(copy, DOCUMENT, broken=True)
    check(copy, broken=True)
    original = [seed / 'target/debug/aigit-disk', '--version']
    if MARKER in subprocess.check_output(original, text=True):
        raise AssertionError('changed the source tree')
    doc.write_text(text)
    main.write_text(code)
    check(copy, DOCUMENT)
    check(copy)
    seed.rename(seed.with_name('hidden'))
    check(copy, DOCUMENT)
    check(copy)


def generated_inputs(tree):
    script = tree / 'aigit-plus/aigit-plugin-kit/build.rs'
    original = script.read_text()
    changed = original.replace('"unknown".to_string()', '"abcdef12".to_string()')
    for data, commit in [(changed, 'abcdef12'), (original, 'unknown')]:
        script.write_text(data)
        check(tree)
        program = tree / 'target/debug/aigit-disk'
        version = json.loads(subprocess.check_output([program, '--version', '--json']))
        if version['commit'] != commit:
            raise AssertionError((commit, version))
    private, = (tree / 'target/debug/build/serde_core').glob('*/out/private.rs')
    data = private.read_text()
    private.write_text(data + '\ncompile_error!("' + MARKER + '");\n')
    result = subprocess.run(['sh', '.aigit/warm', *RUST, '--', '--exact'], cwd=tree,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode != 101 or MARKER not in result.stdout:
        raise AssertionError(('ignored changed generated source', result.stdout[-1600:]))
    private.write_text(data)
    check(tree)


def corrupt(tree, calls, label, expected):
    cache = tree / '.git/aigit-build-cache/v1/rust'
    paths = {'rmeta': '*/out/libaigit_disk-*.rmeta', 'dwarf': '*/out/all-*.dSYM/Contents/Resources/DWARF/*'}
    output, = (tree / 'target/debug/build/aigit-disk').glob(paths[label])
    original = digest(output)
    targets = [p for p in cache.rglob(label) if digest(p) == original]
    if not targets:
        raise AssertionError(('no stored copy', output))
    for file in targets:
        damage(file)
    if digest(output) != original:
        raise AssertionError('shared writes with the stored copy')
    for broken in (True, False):
        shutil.rmtree(tree / 'target')
        calls.write_text('')
        check(tree)
        compiled = calls.read_text().splitlines()
        print(label, 'compiled', compiled, flush=True)
        if (broken and expected not in compiled) or (not broken and compiled):
            raise AssertionError((label, compiled))


def batch(tree, calls):
    # The worker is a disposable tool. A damaged one must never be executed.
    client, = (tree / '.git/aigit-build-cache/v1/rust-client').glob('*/*/program')
    client.write_bytes(b'broken')
    shutil.rmtree(tree / 'target')
    calls.write_text('')
    check(tree)
    if calls.read_text().splitlines() != ['other aigit_warm_client']:
        raise AssertionError(('expected only a client rebuild', calls.read_text()))
    if digest(client) != client.with_name('checksum').read_text().strip():
        raise AssertionError('invalid repaired client')

    # Fail during compilation, not test execution. A disconnected client
    # must release the lock without repeating or publishing this build.
    source = tree / 'aigit-plus/aigit-disk/tests/version.rs'
    original = source.read_text()
    source.write_text(original + '\ncompile_error!("' + MARKER + '");\n')
    shutil.rmtree(tree / 'target')
    calls.write_text('')
    failed = subprocess.run(['sh', '.aigit/warm', *RUST], cwd=tree, capture_output=True, text=True)
    if (failed.returncode != 101 or MARKER not in failed.stderr or
            calls.read_text().splitlines() != ['test all']):
        raise AssertionError(('compiler failure', calls.read_text(), failed.stderr[-700:]))
    source.write_text(original)
    check(tree)
    if calls.read_text().splitlines() != ['test all']:
        raise AssertionError('recompiled after restoring the valid source')


def embedded(tree, calls):
    # Empty the target each time to ask the wrapper, independently of Cargo's
    # mtime decision on an entire copied target. Check raw environment fields
    # sent by Cargo, including a hyphenated name, empty value and newline.
    source = tree / 'aigit-plus/aigit-disk/tests/version.rs'
    source.write_text(source.read_text() + r'''
#[test]
fn external_input() {
    assert!(env!("CARGO_BIN_EXE_aigit-disk").ends_with("/aigit-disk"));
    assert_eq!(env!("WARM_EMPTY"), "");
    assert_eq!(env!("WARM_FIELD"), "first\nsecond", "PROBE_WARM_COPY");
    assert_eq!(include_bytes!("../../../formal/store-golden.json")[0], b'[', "PROBE_WARM_COPY");
}
''')
    fixture = tree / 'formal/store-golden.json'
    content = fixture.read_bytes()
    stat = fixture.stat()
    changed = b'!' + content[1:]
    value = 'first\nsecond'
    for data, field, compile_test in [(content, value, True), (changed, value, True),
                                      (content, value, False), (content, 'other', True),
                                      (content, value, False)]:
        fixture.write_bytes(data)
        os.utime(fixture, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        shutil.rmtree(tree / 'target')
        calls.write_text('')
        env = dict(os.environ, WARM_EMPTY='', WARM_FIELD=field)
        check(tree, [*RUST[:-1], 'version::external_input'], env=env,
              broken=data != content or field != value)
        if calls.read_text().splitlines() != (['test all'] if compile_test else []):
            raise AssertionError(('wrong rebuild for external input', calls.read_text()))


def drivers(tree, scratch):
    # Inspect the effective command handed to the tool, without a real build.
    folder = scratch / 'drivers'
    folder.mkdir()
    for name in ['go', 'cargo', 'cargo-nextest', 'another-tool']:
        tool = folder / name
        tool.write_text(f'''#!{sys.executable} -SB
import json, os, sys
print(json.dumps([os.getenv(os.getenv('TRIAL_FIELD', 'RUSTC_WRAPPER')), sys.argv[1:]]))
''')
        tool.chmod(0o755)
    def invoke(*args, **extra):
        env = dict(os.environ, PATH=str(folder) + os.pathsep + os.environ['PATH'])
        env.update(extra)
        return json.loads(subprocess.check_output(['sh', '.aigit/warm', *args], cwd=tree, env=env))
    for option in ['RUSTC', 'CARGO_BUILD_RUSTC', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER',
                   'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS',
                   'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER', 'AIGIT_WARM_BUILD']:
        settings = {option: '0' if option == 'AIGIT_WARM_BUILD' else 'custom'}
        if invoke('cargo', 'test', **settings) != [settings.get('RUSTC_WRAPPER'), ['test']]:
            raise AssertionError(option)
    if invoke('cargo', 'test', '--help')[0] or invoke('another-tool', 'test')[0]:
        raise AssertionError('unexpected Rust wrapper')
    for option in ['CC', 'HOST_CC', 'CFLAGS', 'HOST_CFLAGS']:
        settings = {option: 'custom', 'TRIAL_FIELD': 'HOST_CC'}
        if invoke('cargo', 'test', **settings)[0] != settings.get('HOST_CC'):
            raise AssertionError(option)
    for option in ['AR', 'ARFLAGS', 'HOST_AR', 'HOST_ARFLAGS']:
        settings = {option: 'custom', 'TRIAL_FIELD': 'HOST_AR'}
        if invoke('cargo', 'test', **settings)[0] != settings.get('HOST_AR'):
            raise AssertionError(option)
    for args in [('cargo', 'nextest', 'run'), ('cargo-nextest', 'nextest', 'run')]:
        wrapper, forwarded = invoke(*args)
        if not wrapper or forwarded != list(args[1:]):
            raise AssertionError(args)
    go = ['build', '-o', 'output', './aigit-plus/aigit-logs']
    if invoke('go', *go, AIGIT_TEST_REBUILD='1') != [None, go]:
        raise AssertionError('forced Go build was intercepted')
    for args in [['build', '-a', *go[1:]], ['build', '-o', 'output', './...', './another'],
                 ['build', '-buildmode=c-shared', *go[1:]],
                 ['build', '-ldflags', '-linkmode=external', *go[1:]]]:
        if invoke('go', *args) != [None, args]:
            raise AssertionError(('custom build was intercepted', args))
    config = scratch / 'goenv'
    config.write_text('GOFLAGS=-a\n')
    for settings in [dict(GOENV=str(config)), dict(GOFLAGS='-a'), dict(GOCACHEPROG='custom')]:
        if invoke('go', *go, **settings)[1] != go:
            raise AssertionError(settings)
    normal = ['test', '-count=1', '-run', 'TestStampFormat', './aigit-plus/aigit-go-kit']
    _, forwarded = invoke('go', *normal)
    if forwarded[:2] != ['test', '-toolexec'] or forwarded[3:] != normal[1:]:
        raise AssertionError(('test arguments or paths changed', forwarded))
    for option in ['-a', '-race', '-exec', '-cover', '-ldflags', '-toolexec', '-gcflags', '-linkshared']:
        args = [*normal, option, 'custom']
        if invoke('go', *args) != [None, args]:
            raise AssertionError(('custom test was intercepted', args))
    for settings in [dict(GOENV=str(config)), dict(GOFLAGS='-a'), dict(AIGIT_TEST_REBUILD='1'),
                     dict(GO_EXTLINK_ENABLED='1'), dict(CGO_LDFLAGS='-lm')]:
        if invoke('go', *normal, **settings) != [None, normal]:
            raise AssertionError(settings)
    print('driver checks passed', flush=True)


def run(scratch):
    seed = scratch / 'seed'
    seed.mkdir()
    archive = scratch / 'repo.tar'
    subprocess.run(['git', 'archive', '--output', archive, 'HEAD'], check=True)
    subprocess.run(['tar', 'xf', archive, '-C', seed], check=True)
    for script in Path('.aigit').glob('warm*'):
        shutil.copy2(script, seed / script)
    subprocess.run(['git', 'init', '-q'], cwd=seed, check=True)
    for key in ['CARGO_TARGET_DIR', 'AIGIT_BUILD_COMMIT', 'AIGIT_BUILD_DIRTY']:
        os.environ.pop(key, None)
    compiler = observe(scratch)
    copy = scratch / 'copy with space'
    full_clone(seed, copy)
    calls = compiler.with_suffix('.calls')
    # The first empty target uses the original tree's cache after a full clone.
    # The source has gone away. All paths must resolve in the receiving tree.
    shutil.rmtree(copy / 'target')
    calls.write_text('')
    check(copy)
    if calls.stat().st_size:
        raise AssertionError(('recompiled after move', calls.read_text()))
    corrupt(copy, calls, 'rmeta', 'lib aigit_disk')
    corrupt(copy, calls, 'dwarf', 'test all')
    batch(copy, calls)
    drivers(copy, scratch)
    generated_inputs(copy)
    embedded(copy, calls)


if __name__ == '__main__':
    image = Path.cwd().parent
    if not image.is_mount() or not (image / 'new/warm_rust.py').is_file():
        raise ValueError('expected a disposable trial volume')
    with tempfile.TemporaryDirectory(dir=image) as folder:
        run(Path(folder))
