"""Measure a new target directory and check exactly what the second tree reused."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile

from warm_concurrent_check import damage, observe_python
from warm_cost_check import KIT, RUST, digest, install_scripts, run, scripts


def observe(folder):
    # Cargo invokes this even when the build goes through RUSTC_WRAPPER.
    # Count actual compilers, not diagnostics Cargo replays from previous runs.
    cc = folder / 'cc'
    cc.write_text('''#!/bin/sh
for input in "$@"; do
    if [ "$prior" = -o ]; then printf '%s\\n' "$input" >> "$0.calls"; fi
    prior=$input
done
exec "$TRIAL_CC" "$@"
''')
    cc.chmod(0o755)
    os.environ['TRIAL_CC'] = shutil.which('cc')
    compiler = folder / 'rustc'
    compiler.write_text('''#!/bin/sh
if [ "$1" = --crate-name ]; then
    crate=$2
    case " $* " in
        *' --crate-name build_script_build '*) kind=script; crate=$CARGO_PKG_NAME ;;
        *' --crate-type proc-macro '*) kind=macro ;;
        *' --emit=dep-info,metadata,link '*) kind=lib ;;
        *' --test '*) kind=test ;;
        *) kind=other ;;
    esac
    printf '%s %s\\n' "$kind" "$crate" >> "$0.calls"
    if [ "$TRIAL_RELOCATABLE" = 1 ]; then
        case "$kind:$crate" in
            macro:*)
                for arg in "$@"; do
                    case "$arg" in extra-filename=*) suffix=${arg#*=} ;; esac
                done
                set -- "$@" -C "link-arg=-Wl,-install_name,@rpath/lib$crate$suffix.dylib" ;;
            lib:aigit_*|other:aigit_disk) set -- "$@" --remap-path-prefix "$PWD=." ;;
            test:all) set -- "$@" --remap-path-prefix "$PWD=." -C codegen-units=16 ;;
            lib:serde|lib:serde_core)
                set -- "$@" --remap-path-prefix "$OUT_DIR=target/${OUT_DIR#"$CARGO_TARGET_DIR"/}" ;;
        esac
    fi
elif [ "$1" = -Vv ]; then
    printf 'probe\\n' >> "$0.probes"
fi
exec "$TRIAL_RUSTC" "$@"
''')
    compiler.chmod(0o755)
    os.environ['TRIAL_RUSTC'] = shutil.which('rustc')
    os.environ['PATH'] = str(folder) + os.pathsep + os.environ['PATH']
    return compiler


def archive_members(archive):
    # rustc assigns a fresh disambiguator to the object names even for two
    # clean builds in the same directory. Compare every member in order.
    names = subprocess.check_output(['ar', '-t', archive], text=True).splitlines()
    with tempfile.TemporaryDirectory(dir=archive.parent) as name:
        subprocess.run(['ar', '-x', archive], cwd=name, check=True)
        objects = Path(name)
        if len(set(names)) != len(names):
            raise AssertionError('duplicate archive members')
        # Apple ar extracts this table with mode 000.
        if '__.SYMDEF' in names:
            (objects / '__.SYMDEF').chmod(0o600)
        members = []
        table = (objects / 'lib.rmeta-link').read_bytes()
        for item in names:
            common = re.sub(r'\.[a-z0-9]{7}\.rcgu\.o$', '.rcgu.o', item)
            if item != common:
                if table.count(item.encode()) != 1:
                    raise AssertionError(('object not listed exactly once', item))
                table = table.replace(item.encode(), common.encode())
            if item != 'lib.rmeta-link':
                members.append((common, digest(objects / item)))
        members.insert(names.index('lib.rmeta-link'), ('lib.rmeta-link', hashlib.sha256(table).hexdigest()))
        return members


def products(target):
    # Check the library pair, the build script itself, and files it generated
    # in this checkout after Cargo ran it.
    result = {}
    build = target / 'debug/build'
    for file in build.glob('*/*/out/*.rlib'):
        crate = file.stem[3:].rsplit('-', 1)[0]
        data = archive_members(file) if crate.startswith('aigit_') else digest(file)
        result['lib ' + crate] = (data, digest(file.with_suffix('.rmeta')))
    for file in build.glob('*/*/out/*.dylib'):
        crate = file.stem[3:].rsplit('-', 1)[0]
        subprocess.run(['codesign', '--verify', file], check=True)
        result['macro ' + crate] = digest(file)
    for file in build.glob('*/*/out/build_script_build'):
        package = file.parents[2]
        output, = [p.parent / 'out' for p in package.glob('*/run')]
        generated = {str(p.relative_to(output)): digest(p) for p in output.rglob('*') if p.is_file()}
        result['script ' + package.name] = (digest(file), generated)
    if not result:
        raise ValueError('expected per-package Cargo build directories')
    return result


def sections(binary):
    # Mach-O 64. Compare each on-disk section, excluding the symbol and
    # signature tables in __LINKEDIT which have absolute debug object names.
    data = binary.read_bytes()
    magic, _, _, _, count = struct.unpack_from('<5I', data)
    if magic != 0xfeedfacf:
        raise AssertionError('expected a 64-bit little-endian Mach-O')
    offset = 32
    result = {}
    for _ in range(count):
        tag, size = struct.unpack_from('<II', data, offset)
        if tag == 0x19:  # LC_SEGMENT_64
            number, = struct.unpack_from('<I', data, offset + 64)
            for i in range(number):
                name, segment, address, length, start = struct.unpack_from(
                    '<16s16sQQI', data, offset + 72 + 80 * i)
                content = data[start:start+length] if start else b''
                result[segment, name] = (address, length, hashlib.sha256(content).digest())
        offset += size
    if not result:
        raise AssertionError('missing sections')
    return result


def programs(root, tree, target, packed=False):
    binary = target / 'debug/aigit-disk'
    test, = [p for p in target.glob('debug/build/aigit-disk/*/out/all-*') if not p.suffix]
    result = []
    for path, file, line in [(binary, 'src/main.rs', 20), (test, 'tests/version.rs', 12)]:
        subprocess.run(['codesign', '--verify', path], check=True)
        result.append(sections(path))
        # A line-table hit alone doesn't mean LLDB can open the source.
        package = root / tree / 'aigit-plus/aigit-disk'
        if packed:
            bundle = path.with_suffix('.dSYM') / 'Contents/Resources'
            dwarf, = (bundle / 'DWARF').iterdir()
            for item in [path, dwarf, *bundle.glob('Relocations/*/*.yml')]:
                if tree != 'src' and os.fsencode(root / 'src') in item.read_bytes():
                    raise AssertionError(('donor path in output', item))
        else:
            with tempfile.TemporaryDirectory(dir=target) as scratch:
                symbols = subprocess.run(['dsymutil', '--flat', '-o', Path(scratch) / 'debug', path],
                                         capture_output=True, cwd=package, check=True)
                if symbols.stderr:
                    raise AssertionError(symbols.stderr[:500])
        name = Path(file).name
        commands = ['-o', f'image lookup -v -f {name} -l {line}']
        if packed:
            commands.extend(['-o', f'source list -f {name} -l {line}'])
        output = subprocess.check_output(['lldb', '--no-lldbinit', '-b', *commands, path],
                                         cwd=package, text=True)
        if packed:
            source = package / file
            code = source.read_text().splitlines()[line - 1].strip()
            if not code or code not in output or str(source) not in output:
                raise AssertionError(('wrong source path', source, output[-500:]))
    for flag in ('--version', '-V', '--help'):
        result.append(subprocess.check_output([binary, flag]))
    return result


def exact_programs(target, package='aigit-disk'):
    test, = [p for p in target.glob(f'debug/build/{package}/*/out/all-*') if not p.suffix]
    hashes = []
    for program in [target / 'debug' / package, test]:
        resources = (program.with_suffix('.dSYM') / 'Contents/Resources').resolve()
        dwarf, = (resources / 'DWARF').iterdir()
        relocation, = resources.glob('Relocations/*/*.yml')
        header, entries = relocation.read_bytes().split(b'\nrelocations:\n', 1)
        # Parse the header independently, then compare the entire remaining
        # table byte for byte without the directory-dependent path and padding.
        path = subprocess.check_output(['ruby', '-ryaml', '-e',
                                        'print YAML.safe_load(STDIN.read).fetch("binary-path")'],
                                       input=header)
        if path != os.fsencode(resources.parents[1].with_suffix('')) or not entries:
            raise AssertionError(('wrong relocation header', path))
        hashes.extend([digest(program), digest(dwarf), hashlib.sha256(entries).hexdigest()])
    return hashes


def measure(root, compiler, side, tree, label, target):
    native = side in ('direct', 'relocatable')
    with scripts(root, 'new' if native else side):
        calls = compiler.with_suffix('.calls')
        probes = compiler.with_suffix('.probes')
        links = compiler.with_name('cc.calls')
        links.write_text('')
        calls.write_text('')
        probes.write_text('')
        os.environ['CARGO_TARGET_DIR'] = str(target)
        os.environ['AIGIT_WARM_BUILD'] = '0' if native else '1'
        os.environ['TRIAL_RELOCATABLE'] = '1' if side == 'relocatable' else '0'
        run(root, label, [(root / tree, RUST)])
        compiled = calls.read_text().splitlines()
        moved = side == 'new' and tree == 'other'
        if moved and compiled:
            raise AssertionError(('cross-directory recompile', compiled))
        if not moved and compiled.count('test all') != 1:
            raise AssertionError(compiled)
        cc = len(links.read_text().splitlines())
        if moved and cc != 0:
            raise AssertionError(('unexpected link count', cc))
        executables = programs(root, tree, target, packed=side == 'new')
        libraries = products(target)
        reused = sorted(name for name in libraries if name not in compiled)
        versions = len(probes.read_text().splitlines())
        print(json.dumps(dict(label=label, reused=reused, rustc=len(compiled), cc=cc, probes=versions)), flush=True)
        if side != 'new' and reused:
            raise AssertionError('baseline did not compile all libraries')
        calls.write_text('')
        links.write_text('')
        run(root, label + '-fresh', [(root / tree, RUST)])
        if calls.stat().st_size or links.stat().st_size:
            raise AssertionError('unchanged Cargo rebuild: ' + calls.read_text() + links.read_text())
        return libraries, reused, executables


def native_go(tree, output, side):
    # Cargo exports the old RUSTC_WORKSPACE_WRAPPER to the Rust test. The
    # old nested Go build therefore bypassed the helper, retaining paths.
    import tomllib
    version = tomllib.loads((tree / 'Cargo.toml').read_text())['workspace']['package']['version']
    flags = f'-X {KIT}.Version={version} -X {KIT}.Commit=unknown -X {KIT}.Dirty=0'
    options = ['-trimpath', '-buildvcs=false'] if side == 'new' else []
    output.unlink(missing_ok=True)
    subprocess.run(['go', 'build', *options, '-ldflags', flags, '-o', output,
                    './aigit-plus/aigit-files'], cwd=tree, check=True)
    return digest(output)


def mixed(root, rounds):
    # This case really runs a Rust test, which builds and calls the Go plugin.
    # Go replays stdout/stderr on cache hits. Count tool starts separately.
    case = 'go_entry_is_available_to_other_packages'
    command = ['cargo', 'test', '--locked', '-p', 'aigit-test-kit', '--test', 'go',
               case, '--', '--exact', '--nocapture']
    os.environ['AIGIT_WARM_TRACE'] = '1'
    for variable in ('AIGIT_BUILD_COMMIT', 'AIGIT_BUILD_DIRTY'):
        os.environ.pop(variable, None)
    with tempfile.TemporaryDirectory(dir=root) as name:
        scratch = Path(name)
        observe_python(scratch)
        compiler = observe(scratch)
        counters = {'rustc': compiler.with_suffix('.calls'), 'cc': scratch / 'cc.calls',
                    'compiles': scratch / 'python3.compiles', 'links': scratch / 'python3.links',
                    'tools': scratch / 'go.tools', 'helpers': scratch / 'python3.helpers'}
        original = None
        for n in range(rounds + 1):
            tree = 'other' if n else 'src'
            target = scratch / ('second target' if n else 'first')
            os.environ['CARGO_TARGET_DIR'] = str(target)
            for side in (('new', 'old') if n % 2 else ('old', 'new')):
                with scripts(root, side):
                    reference = native_go(root / tree, scratch / 'reference', side)
                    for file in counters.values():
                        file.write_text('')
                    label = side + ('-mixed' if n else '-mixed-prepare')
                    run(root, label, [(root / tree, command)])
                    log = (root / 'worker-0.log').read_text()
                    if f'test {case} ... ok' not in log:
                        raise AssertionError(log[-1500:])
                    actual = digest(target / 'debug/aigit-files')
                    if actual != reference:
                        raise AssertionError(('Rust test differs from Go', side, actual, reference))
                    counts = {k: len(f.read_text().splitlines()) for k, f in counters.items()}
                    if side == 'new':
                        if original is not None and original != actual:
                            raise AssertionError('different Go executable after moving')
                        original = actual
                        if counts['tools'] != 1:
                            raise AssertionError('missed the Go tool entry point')
                        if n and any(counts[k] for k in ('rustc', 'cc', 'compiles', 'links', 'helpers')):
                            raise AssertionError(('unexpected rebuild', counts))
                    else:
                        # The old driver uses go list, outside the tool hook.
                        counts = {k: counts[k] for k in ('rustc', 'cc')}
                    if (not n or side == 'old') and not counts['rustc']:
                        raise AssertionError(('missing cold control', counts))
                    print(json.dumps(dict(mixed=label, **counts)), flush=True)
                    shutil.rmtree(target)
    install_scripts(root, 'new')


def relinked_data(file):
    # The linker can change LC_UUID on a genuine relink. Check the code
    # signature independently and compare every other byte, including DWARF.
    data = bytearray(file.read_bytes())
    count, = struct.unpack_from('<I', data, 16)
    offset = 32
    uuid = None
    for _ in range(count):
        tag, size = struct.unpack_from('<II', data, offset)
        if tag == 0x1b and size == 24:
            uuid = data[offset + 8:offset + size]
            data[offset + 8:offset + size] = bytes(16)
        if tag == 0x1d:
            start, length = struct.unpack_from('<II', data, offset + 8)
            data[start:start + length] = bytes(length)
        offset += size
    if not uuid:
        raise AssertionError('missing Mach-O UUID')
    return uuid, hashlib.sha256(data).hexdigest()


def verify_link(shared):
    program = shared / 'program'
    subprocess.run(['codesign', '--verify', program], check=True)
    binary_id, binary_hash = relinked_data(program)
    debug_id, debug_hash = relinked_data(shared / 'dwarf')
    if binary_id != debug_id:
        raise AssertionError('wrong debug symbols after relink')
    return binary_hash, debug_hash


def repair_links(root, tree, target, source, original, donor, calls, links):
    # Three revisions share a single link. Repair it in another checkout,
    # then restore all references, including the original producer's revision.
    cache = root / 'src/.git/aigit-build-cache/v1/rust'
    comment = original + b'\n// 0\n'
    earlier = original + b'\n// after 0\n'
    refs = {}
    for path in cache.glob('*/*/record.json'):
        record = json.loads(path.read_bytes())
        if 'shared' in record:
            entry = path.parents[1] / 'links' / record['shared']
            refs.setdefault(entry, []).append(path.parent)
    shared, = [p for p in refs if len(refs[p]) >= 3]
    baseline = verify_link(shared)
    if digest(shared / 'program') != donor[3] or digest(shared / 'dwarf') != donor[4]:
        raise AssertionError('wrong initial shared link')
    for file, first, second in [('program', comment, earlier), ('dwarf', earlier, comment)]:
        stored = shared / file
        damage(stored)
        for n, data in enumerate([first, second, original, first]):
            source.write_bytes(data)
            calls.write_text('')
            links.write_text('')
            run(root, 'repair-' + file, [(tree, RUST)])
            compiled = calls.read_text().splitlines()
            linked = len(links.read_text().splitlines())
            print(file, 'compiled', compiled, 'linked', linked, flush=True)
            if compiled != (['test all'] if n == 0 else []) or linked != int(n == 0):
                raise AssertionError(('unexpected rebuild after repair', compiled, linked))
            if n == 0 and verify_link(shared) != baseline:
                raise AssertionError('link output changed outside UUID and signature')
            expected = [*donor[:3], digest(shared / 'program'), digest(shared / 'dwarf'), donor[5]]
            if exact_programs(target) != expected:
                raise AssertionError(('incorrect link repair', file))
        if any((p / file).exists() for p in refs[shared]):
            raise AssertionError('stored more than one copy of the shared link')


def stages(root, rounds):
    # Start with a real old target, then exercise the new entry on that same
    # target. Next, change the sources in a different checkout. A changed test
    # needs rustc, but the link inputs can match an earlier, non-latest result.
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name:
        scratch = Path(name)
        compiler = observe(scratch)
        calls = compiler.with_suffix('.calls')
        links = scratch / 'cc.calls'
        target = scratch / 'upgrade'
        os.environ['CARGO_TARGET_DIR'] = str(target)
        for side in ['old', 'new']:
            with scripts(root, side):
                calls.write_text('')
                links.write_text('')
                run(root, side + '-upgrade', [(root / 'src', RUST)])
                print('upgrade', side, calls.read_text().splitlines(),
                      'links', len(links.read_text().splitlines()), flush=True)
        with scripts(root, 'new'):
            # Ensure the donor was produced entirely by the new configuration.
            shutil.rmtree(target)
            run(root, 'clean-donor', [(root / 'src', RUST)])
            donor = exact_programs(target)
            tree = root / 'other'
            target = scratch / "it's a new directory"
            os.environ['CARGO_TARGET_DIR'] = str(target)
            source = tree / 'aigit-plus/aigit-disk/tests/version.rs'
            original = source.read_bytes()
            assertion = b'assert_eq!(name, "aigit-disk");'
            try:
                for n in range(rounds):
                    marker = f'aigit-risk-{n}'.encode()
                    incorrect = original.replace(assertion, assertion.replace(b'aigit-disk', marker))
                    for label, data, expected in [('comment', original + f'\n// {n}\n'.encode(), 0),
                                                  ('changed', incorrect, 101),
                                                  ('earlier', original + f'\n// after {n}\n'.encode(), 0),
                                                  ('return', original, 0)]:
                        source.write_bytes(data)
                        calls.write_text('')
                        links.write_text('')
                        run(root, 'stage-' + label, [(tree, RUST)], expected)
                        compiled = calls.read_text().splitlines()
                        linked = len(links.read_text().splitlines())
                        print(label, 'compiled', compiled, 'linked', linked, flush=True)
                        if compiled != ([] if label == 'return' else ['test all']):
                            raise AssertionError(compiled)
                        if linked != int(bool(expected)):
                            raise AssertionError('unexpected link count')
                        if expected:
                            if marker not in (root / 'worker-0.log').read_bytes():
                                raise AssertionError('wrong test failure')
                        elif exact_programs(target) != donor:
                            raise AssertionError('different program after source-only change')
                repair_links(root, tree, target, source, original, donor, calls, links)
                programs(root, 'other', target, packed=True)
            finally:
                source.write_bytes(original)


def race(root, rounds):
    # Every trial starts without a shared Rust store. Use a distinct tool
    # path each time so an earlier round cannot satisfy these requests.
    os.environ['AIGIT_WARM_TRACE'] = '1'
    prior = os.environ['PATH']
    for n in range(rounds):
        os.environ['PATH'] = prior
        with tempfile.TemporaryDirectory(dir=root) as name, scripts(root, 'new'):
            folder = Path(name)
            calls = observe(folder).with_suffix('.calls')
            targets = [folder / f'cold {i}' for i in range(2)]
            commands = [(root / tree, [*RUST[:2], '--target-dir', target, *RUST[2:]])
                        for tree, target in zip(('src', 'other'), targets, strict=True)]
            run(root, 'two-cold', commands)
            first, second = map(exact_programs, targets)
            compiled = calls.read_text().splitlines()
            units = [line for line in compiled if line != 'other aigit_warm_client']
            links = (folder / 'cc.calls').read_text().splitlines()
            print(json.dumps(dict(rustc=len(units), cc=len(links), builds=units)), flush=True)
            if first != second or len(units) != 49 or len(set(units)) != len(units):
                raise AssertionError('two simultaneous cold builds produced different or repeated units')
            calls.write_text('')
            run(root, 'two-fresh', commands)
            if calls.stat().st_size:
                raise AssertionError('unexpected rebuild after concurrent publication')
    os.environ['PATH'] = prior


def readers(root, rounds):
    # Isolate the cost of making a reader queue behind another reader. Both
    # modes share a single prepared store. Alter only the disposable copy.
    os.environ['AIGIT_WARM_TRACE'] = '1'
    source = (root / 'new/warm_rust.py').read_text()
    optimistic = '        if self.group.is_dir() and self.try_read():\n            return True\n'
    if source.count(optimistic) != 1:
        raise ValueError('missing read-before-lock step')
    with tempfile.TemporaryDirectory(dir=root) as name, scripts(root, 'new'):
        folder = Path(name)
        calls = observe(folder).with_suffix('.calls')
        targets = [folder / f'work {i}' for i in range(4)]
        commands = [(root / tree, [*RUST[:2], '--target-dir', target, *RUST[2:]])
                    for tree, target in zip(('src', 'other') * 2, targets, strict=True)]
        run(root, 'readers-prepare', commands[:1])
        original = exact_programs(targets[0])
        try:
            for n in range(rounds):
                for mode in (('serial', 'parallel') if n % 2 == 0 else ('parallel', 'serial')):
                    text = source.replace(optimistic, '') if mode == 'serial' else source
                    for tree in ('src', 'other'):
                        (root / tree / '.aigit/warm_rust.py').write_text(text)
                    for target in targets:
                        if target.exists():
                            shutil.rmtree(target)
                    calls.write_text('')
                    result = run(root, mode, commands)
                    if calls.stat().st_size or any(exact_programs(p) != original for p in targets):
                        raise AssertionError(('recompiled or changed output', calls.read_text()))
                    waits = result.get('wait_ns', [])
                    print(json.dumps(dict(readers=mode, queue=sum(waits), waits=len(waits))), flush=True)
        finally:
            install_scripts(root, 'new')


def compare(root, rounds):
    os.environ['AIGIT_WARM_TRACE'] = '1'
    with tempfile.TemporaryDirectory(dir=root) as name:
        scratch = Path(name)
        compiler = observe(scratch)
        target = scratch / 'first'
        measure(root, compiler, 'old', 'src', 'old-registry-prepare', target)
        shutil.rmtree(target)
        measure(root, compiler, 'new', 'src', 'new-registry-prepare', target)
        original = exact_programs(target)
        shutil.rmtree(target)
        # RUSTC_WORKSPACE_WRAPPER changes Cargo's metadata for local crates.
        # Compare bytes to a native build, including the local build script.
        target = scratch / 'second target'
        baseline, _, direct = measure(root, compiler, 'direct', 'other', 'direct-empty', target)
        shutil.rmtree(target)
        control, _, outputs = measure(root, compiler, 'relocatable', 'other', 'macro-control', target)
        shutil.rmtree(target)
        if direct[2:] != outputs[2:]:
            raise AssertionError('adjusted paths changed program output')
        changed = {name for name in control if baseline.get(name) != control[name]}
        expected = {'macro clap_derive', 'macro serde_derive', 'lib serde', 'lib serde_core',
                    'lib serde_json', 'lib aigit_disk', 'lib aigit_plugin_kit', 'lib aigit_test_kit'}
        if not changed.issubset(expected):
            raise AssertionError(('unexpected effects of adjusted paths', changed))
        for n in range(rounds):
            observed = {}
            for side in (('old', 'new') if n % 2 == 0 else ('new', 'old')):
                observed[side] = measure(root, compiler, side, 'other', side + '-empty', target)
                if side == 'new' and exact_programs(target) != original:
                    raise AssertionError('moved executable or symbols differ')
                shutil.rmtree(target)
            actual, reused, programs_seen = observed['new']
            if programs_seen != outputs:
                raise AssertionError(('different program sections or output',
                                      [i for i, p in enumerate(outputs) if p != programs_seen[i]]))
            different = [lib for lib in control if actual.get(lib) != control[lib]]
            if different:
                raise AssertionError(('missing or different cross-directory outputs', different))
            if set(reused) != set(control):
                raise AssertionError(('missing reuse', sorted(set(control) - set(reused))))
    install_scripts(root, 'new')


if __name__ == '__main__':
    image = Path(sys.argv[1]).resolve()
    if not image.is_mount() or not (image / 'new/warm_rust.py').is_file():
        raise ValueError('expected a disposable image with old and new entry points')
    modes = {(): compare, ('--mixed',): mixed, ('--stages',): stages, ('--readers',): readers,
             ('--race',): race}
    experiment = modes[tuple(sys.argv[3:])]
    experiment(image, int(sys.argv[2]))
