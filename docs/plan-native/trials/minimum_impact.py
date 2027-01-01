"""Replay Park.Impact on macOS/APFS from the repository root (Python 3.11+)."""

from contextlib import ExitStack
import hashlib
import importlib
import io
from itertools import product
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tarfile
import tempfile
from types import SimpleNamespace
from unittest.mock import create_autospec


LANDING = 'fd1d412f7a6ddbdf6e85b8733950d3c39fef24c9'
BASE = 'f6257573e929c3b6e81c67405dc636cd5f6b9330'
MAC = 'fc229bf2c22acb5cce6153cfabbeae8339185a9d'
SHARED = 'fdaf4ac763ca0442e5803a61bba899e072e65406'
# Paths returned by the kernel for MAC vs fdaf4ac76 at BASE.
CONFLICTS = {'.aigit/warm', '.aigit/warm-go', '.aigit/warm.py', '.aigit/warm_go.py',
             '.aigit/warm_rust.py', 'docs/plan-native/README.md',
             'docs/plus/disk/README.md', 'docs/plus/test-warm.md'}


def history():
    log = subprocess.check_output(['git', 'log', '--first-parent', '--reverse', '--no-renames',
                                   '--format=@@%H', '--name-only', BASE + '..' + MAC], text=True)
    changes = {}
    for item in log.split('@@')[1:]:
        commit, *paths = item.strip().splitlines()
        changes[commit] = set(paths) - {''}
    touched = [commit for commit, paths in changes.items() if paths & CONFLICTS]
    queries = ''.join(json.dumps(dict(protocol=2, op='merge', base=BASE, tree=c, theirs=SHARED))
                      + '\n' for c in touched)
    answers = subprocess.check_output(['aigit', 'request', '--stream'], input=queries, text=True)
    for commit, line in zip(touched, answers.splitlines(), strict=True):
        answer = json.loads(line)
        assert answer['ok'] and changes[commit] & CONFLICTS <= set(answer['conflicts'])
    assert touched[-1] == MAC and set(answer['conflicts']) == CONFLICTS
    # Separate structural model: freeze every revision of a conflicted path.
    # Later edits require all earlier revisions of that path.
    held = set()
    direct = propagated = pieces = propagated_edits = 0
    for files in changes.values():
        pieces += len(files & CONFLICTS)
        direct += bool(files & CONFLICTS)
        if files & (CONFLICTS | held):
            held.update(files)
            propagated += 1
            propagated_edits += len(files)
    first = next(i for i, files in enumerate(changes.values()) if files & CONFLICTS)
    print('landings', len(changes), 'suffix', len(changes) - first, 'direct', direct,
          'propagated', propagated, 'propagated edits', propagated_edits,
          'direct edits', pieces, '/', sum(map(len, changes.values())))
    for path in INTERFACES:
        assert [k for k, paths in changes.items() if '.aigit/' + path in paths] == [LANDING]
    return answer['tree']


def historical(name, new):
    revision = LANDING if new else LANDING + '^'
    return subprocess.check_output(['git', 'show', f'{revision}:.aigit/{name}'])


def receivers(root):
    # Load Batch.finish and the signature of Build.save from each revision.
    result = []
    for new in (False, True):
        folder = root / str(new)
        folder.mkdir()
        for name in ['warm', 'warm_channel', 'warm_tools', 'warm_rust', 'warm_batch']:
            (folder / (name + '.py')).write_bytes(historical(name + '.py', new))
            sys.modules.pop(name, None)
        sys.path.insert(0, str(folder))
        try:
            result.append(importlib.import_module('warm_batch'))
        finally:
            sys.path.pop(0)
    return result


def decode(module, packet):
    build = create_autospec(module.Build, instance=True)
    with ExitStack() as scope:
        writer, reader = socket.socketpair()
        scope.enter_context(writer)
        scope.enter_context(reader)
        writer.sendall(packet)
        writer.shutdown(socket.SHUT_WR)
        key = reader.fileno()
        batch = SimpleNamespace(pending={key: (scope, reader, Path.cwd(), build)})
        module.Batch.finish(batch, key)
    return build.save.call_args.args if build.save.called else ()


# Exercise the historical sender with a real compiler. Capture its framed
# response to decode separately with each version of Batch.finish.
HARNESS = br'''
#[test]
fn capture() {
    let (worker, mut listener) = UnixStream::pair().unwrap();
    let run = std::thread::spawn(move || {
        compile(worker, b"rustc\0probe.rs\0-o\0probe").unwrap();
    });
    let mut size = [0; 8];
    listener.read_exact(&mut size).unwrap();
    let mut packet = size.to_vec();
    packet.resize(8 + u64::from_be_bytes(size) as usize, 0);
    listener.read_exact(&mut packet[8..]).unwrap();
    drop(listener);
    run.join().unwrap();
    fs::write("packet", packet).unwrap();
}
'''


def go_hit(root, client, program):
    key = '-buildid=impact'
    name = hashlib.sha256(json.dumps(key).encode()).hexdigest()
    entry = root / 'aigit-build-cache/v1/go-link' / name
    entry.mkdir(parents=True, exist_ok=True)
    (entry / 'program').write_bytes(program)
    (entry / 'program').chmod(0o755)
    (entry / 'checksum').write_text(hashlib.sha256(program).hexdigest())
    tag = entry / 'CACHEDIR.TAG'
    tag.write_text('Signature: 8a477f597d28d172789f06886806bc55\n'
                   '{"version":1,"cost_ns":1,"lock":"self","hits":0}\n')
    output = root / 'restored'
    output.unlink(missing_ok=True)
    subprocess.run([client, 'go-tool', 'link', '-o', output, key], cwd=root,
                   env=dict(os.environ, AIGIT_WARM_COMMON=str(root)), check=True)
    assert output.read_bytes() == program and subprocess.check_output([output]) == b'go-ok\n'
    return json.loads(tag.read_text().splitlines()[1])['hits']


def compile_packet(root, source):
    path = root / 'probe_client.rs'
    path.write_bytes(source + HARNESS)
    client = root / 'capture'
    subprocess.run(['rustc', '--edition=2021', '--test', path, '-o', client], cwd=root, check=True)
    run = subprocess.run([client, '--nocapture'], cwd=root, capture_output=True, check=True)
    assert run.stderr and subprocess.check_output([root / 'probe']) == b'rust-ok\n'
    return (root / 'packet').read_bytes(), run.stderr


def observe(root):
    readers = receivers(root)
    (root / 'probe.go').write_text('package main\nimport "fmt"\nfunc main(){fmt.Println("go-ok")}\n')
    subprocess.run(['go', 'build', '-o', 'original', 'probe.go'], cwd=root, check=True)
    program = (root / 'original').read_bytes()
    (root / 'probe.rs').write_text('fn main() { let unused = 1; println!("rust-ok"); }\n')
    originals = [historical('warm_client.rs', new) for new in (False, True)]
    marker = b'fn compile('
    assert all(src.count(marker) == 1 for src in originals)
    valid = {}
    for go, sender in product((False, True), repeat=2):
        source = originals[go].split(marker)[0] + marker + originals[sender].split(marker)[1]
        path = root / 'client.rs'
        path.write_bytes(source)
        client = root / 'client'
        subprocess.run(['rustc', '--edition=2021', path, '-o', client], cwd=root, check=True)
        hits = go_hit(root, client, program)
        assert hits == int(go)
        packet, diagnostics = compile_packet(root, source)
        for receiver, module in enumerate(readers):
            saved = decode(module, packet)
            intact = bool(saved) and saved[0] == diagnostics
            timing = intact and len(saved) == 2 and saved[1] > 0
            assert intact == (sender == receiver) and timing == (sender and receiver)
            if intact:
                valid[go, sender, bool(receiver)] = 2 - hits - int(timing)
    return valid


def sources(tree):
    data = subprocess.check_output(['git', 'archive', '--format=tar', tree, '.aigit'])
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        return {Path(item.name).name: archive.extractfile(item).read() for item in archive
                if item.isfile() and item.name.startswith('.aigit/warm')}


def check_calls(packet, diagnostics, root):
    # Keep storage out of the experiment, but enforce both real callee signatures.
    batch = importlib.import_module('warm_batch')
    build = create_autospec(batch.Build, instance=True)
    with ExitStack() as scope:
        writer, reader = socket.socketpair()
        scope.enter_context(writer)
        scope.enter_context(reader)
        writer.sendall(packet)
        writer.shutdown(socket.SHUT_WR)
        owner = SimpleNamespace(pending={reader: (scope, root, build)})
        batch.Batch.finish(owner, reader, SimpleNamespace(unregister=lambda _: None))
    if not build.save.called or build.save.call_args.args != (diagnostics,):
        return False
    link = importlib.import_module('warm_link')
    link.publish = create_autospec(link.publish)
    unit = SimpleNamespace(depfile=root / 'probe.d', files={})
    link.Link.save(SimpleNamespace(links=root), {'link': 'probe', 'link_ns': 1}, unit, False)
    return link.publish.call_count == 1


INTERFACES = ['warm_client.rs', 'warm_batch.py', 'warm_symbols.py', 'warm_link.py']


def historical_interfaces(root, merged):
    # Freeze the eight conflicts at SHARED. Of the remaining changes in the
    # cache driver these four single-revision files exchange data with them.
    old, new = sources(SHARED), sources(merged)
    packets = [compile_packet(root, version['warm_client.rs']) for version in (old, new)]
    folder = root / 'interfaces'
    folder.mkdir()
    for name, src in old.items():
        (folder / name).write_bytes(src)
    sys.path.insert(0, str(folder))
    valid = []
    try:
        for bits in product((False, True), repeat=len(INTERFACES)):
            for name, enabled in zip(INTERFACES, bits):
                (folder / name).write_bytes((new if enabled else old)[name])
            for name in old:
                sys.modules.pop(Path(name).stem, None)
            try:
                if check_calls(*packets[bits[0]], root):
                    valid.append(bits)
            except (ImportError, TypeError) as error:
                # Incompatible imports or a call rejected by the callee.
                if sum(bits) == 1:
                    print(INTERFACES[bits.index(True)], type(error).__name__, str(error)[:70])
                continue
    finally:
        sys.path.pop(0)
    print('historical interface choices passing', valid)
    assert valid == [(False, False, False, False)]


def compare(valid):
    for blocked in product((False, True), repeat=3):
        choices = {bits: cost for bits, cost in valid.items()
                   if not any(on and stop for on, stop in zip(bits, blocked))}
        # First compute the optimum without imposing any grouping policy.
        optimum = min(choices.values())
        whole = min(cost for (g, s, r), cost in choices.items() if g == s == r)
        file = min(cost for (g, s, r), cost in choices.items() if g == s)
        paired = min(cost for (g, s, r), cost in choices.items() if s == r)
        g, s, r = blocked
        assert optimum == int(g) + int(s or r) == paired
        assert file == whole == 2 * int(any(blocked))
        print('blocked', ''.join(str(int(b)) for b in blocked), 'minimum', optimum,
              'whole', whole, 'file', file, 'paired', paired)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    sys.dont_write_bytecode = True
    tree = history()
    with tempfile.TemporaryDirectory() as scratch:
        compare(observe(Path(scratch)))
        historical_interfaces(Path(scratch), tree)
