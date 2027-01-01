"""rustc entry for tests, relocatable libraries and build scripts."""

import os
import sys

if __name__ == '__main__' and sys.version_info < (3, 11):
    os.execvp(sys.argv[1], sys.argv[1:])

from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import time

from warm import (CACHE_ERRORS, cache_root, check_times, generation, input_sums, key,
                  publish, read_turn, remember, restore, same_contents, trace, turn)
from warm_tools import compiler_identity


RUST_ERRORS = CACHE_ERRORS + (struct.error,)


def libraries(args, generated):
    paths = set()
    native = set()
    required = set()
    metadata_only = '--emit=dep-info,metadata,link' in args and 'lib' in args
    if generated:
        paths.add(generated)
    for index, arg in enumerate(args):
        if arg == '--extern' and args[index + 1] != 'proc_macro':
            paths.add(Path(args[index + 1].split('=', 1)[1]))
        if arg == '-l':
            kind, name = args[index + 1].split('=', 1)
            if kind != 'static':
                raise ValueError('untracked native library')
            required.add(f'lib{name}.a')
        if arg == '-L':
            kind, path = args[index + 1].split('=', 1)
            folder = Path(path)
            if kind == 'native':
                for item in folder.iterdir():
                    if not item.is_file() or item.is_symlink():
                        raise ValueError('unknown native library input')
                    if item.suffix == '.a':
                        paths.add(item)
                        native.add(item.name)
                    elif item.name != 'flag_check' and item.suffix not in ('.o', '.c', '.txt', '.rs'):
                        raise ValueError('unknown native library input')
                continue
            if kind != 'dependency':
                raise ValueError('custom library search path')
            for item in folder.iterdir():
                # An rlib can be compiled as soon as rustc emits the dependency's
                # metadata. Cargo may be writing its matching archive in parallel.
                if metadata_only and item.suffix == '.rlib' and item.with_suffix('.rmeta').is_file():
                    continue
                if item.suffix in ('.a', '.rlib', '.rmeta', '.dylib', '.so'):
                    paths.add(item)
    if not required.issubset(native):
        raise ValueError('static library outside the build')
    return paths


def profile_index(root, folder):
    build = folder.parents[2] if folder.name == 'out' and len(folder.parents) >= 3 else folder
    return root / 'inputs' / key(str(build.absolute()))


def link_inputs(index, paths, started, base, batch):
    if not paths:
        return {}, {}
    if batch is not None:
        # A new target mostly uses files this batch just restored. Keep their
        # verified digests together until Cargo exits. Check the actual file
        # and generation on *every* use, just like an on-disk lookup.
        saved = batch.libraries.setdefault(index, {})
        sums, stamps, updates = input_sums(saved, paths, started, parallel=True)
        saved.update(updates)
    else:
        # Keep the lock only for checking shared inputs, never for rustc.
        memo = index / 'libraries'
        with turn(index):
            saved = json.loads(memo.read_bytes()) if memo.exists() else {}
            sums, stamps, updates = input_sums(saved, paths, started, parallel=True)
            if updates:
                remember(memo, saved | updates)
    return {str(p.relative_to(base) if base else p): value for p, value in sums.items()}, stamps


def remember_libraries(index, verified):
    memo = index / 'libraries'
    with turn(index):
        saved = json.loads(memo.read_bytes()) if memo.exists() else {}
        remember(memo, saved | verified)


def verify_libraries(stamps, started):
    # Cargo hard-links completed outputs into deps/. This changes ctime, but
    # leaves the same file and content generation observable during this build.
    for path, previous in stamps.items():
        if path.stat().st_ctime_ns > started:
            current = generation(path)
            if not same_contents(previous, current):
                raise ValueError(f'library changed during compilation: {path}')


def dependencies(depfile, generated):
    # rustc repeats each input on its own line, escaping spaces but leaving
    # quotes and tabs literal. Check against the complete dependency list.
    lines = depfile.split('\n')
    paths = [line[:-1] for line in lines if line.endswith(':') and not line.startswith('# env-dep:')]
    if not paths or not lines[0].endswith(': ' + ' '.join(paths)):
        raise ValueError('unknown rustc dependency list')
    sources = [path.replace('\\ ', ' ') for path in paths]
    variables = [line.removeprefix('# env-dep:').split('=', 1)[0]
                 for line in lines if line.startswith('# env-dep:')]
    if generated:
        # The generated file is verified separately against the receiving
        # build script's output. Both entries must be present in rustc's list.
        sources.remove(str(generated))
        variables.remove('OUT_DIR')
    return [sources, variables]


def fingerprint(inputs, links, started, digests, unit, root):
    sources, names = inputs
    paths = [Path(name) for name in sources]
    if unit.base:
        # A package can include hundreds of files from the same directory,
        # including relative paths through '..'. Resolve each parent once.
        cwd = Path.cwd()
        parents = {path if path.is_symlink() else path.parent for path in paths}
        if not all(parent.resolve().is_relative_to(cwd) for parent in parents):
            raise ValueError('input outside the package or workspace')
    missing = set(paths).difference(digests)
    if missing:
        # Keep observations per source tree, independent of the target and
        # package configuration. Another checkout has its own file identities.
        memo = root / 'observed' / key([os.getcwd(), sources])
        saved = json.loads(memo.read_bytes()) if memo.exists() else {}
        sums, _, updates = input_sums(saved, missing, started)
        digests.update(sums)
        if updates:
            remember(memo, saved | updates)
    if len(missing) != len(paths):
        check_times((p for p in paths if p not in missing), started)
    return key([{name: unit.env.get(name) for name in names},
                {str(path): digests[path] for path in paths}, links])


def lookup(group, unit, links, started, digests):
    # One index entry per distinct file and environment list, not per revision.
    for index in group.glob('*.json'):
        inputs = json.loads(index.read_bytes())
        try:
            checksum = fingerprint(inputs, links, started, digests, unit, group.parent)
        except FileNotFoundError:
            continue  # A different revision may have removed this dependency.
        directory = group / checksum
        if unit.base and not directory.is_dir():
            directory = group / unit.local_key(checksum)
        candidate = directory / 'record.json'
        if candidate.is_file():
            record = json.loads(candidate.read_bytes())
            if dependencies(record['depfile'], record.get('generated')) == inputs:
                return directory, record
    return None


def reviewed_macro(library, consumer, cargo):
    # Identify the actual producer from rustc's source list. A same-named
    # local patch or a new version does not inherit the review. The dylib
    # itself is also a normal, content-checked --extern input.
    if library.suffix != '.dylib':
        return False
    dep = library.with_name(library.stem.removeprefix('lib') + '.d')
    sources, _ = dependencies(dep.read_text(), None)
    entry = Path(sources[0]).relative_to(cargo / 'registry/src')
    index, package, *path = entry.parts
    if not index.startswith('index.crates.io-') or path != ['src', 'lib.rs']:
        return False
    # gix-macros transforms the supplied tokens. Successful rustversion
    # expansions use the compiler version embedded from version.expr.
    # serde and clap only re-export the named derive macros at this step.
    return (package in ('gix-macros-0.2.2', 'rustversion-1.0.23') or
            (package, consumer) in {('serde_derive-1.0.229', ('serde', '1.0.229')),
                                    ('clap_derive-4.6.9', ('clap', '4.6.10'))})


def movable_args(args, folder, base, consumer, cargo, package):
    # Only Cargo's per-unit directories are movable. Keep the source names,
    # features, crate hashes and exact dependency paths below build/.
    if (base.name != 'build' or folder.name != 'out'
            or folder.parents[1].name != package):
        raise ValueError('expected a per-unit build directory')
    normalized = args.copy()
    for i, arg in enumerate(args):
        if arg == '--out-dir':
            normalized[i + 1] = str(Path(args[i + 1]).relative_to(base))
        elif arg == 'incremental=' + str(base.parent / 'incremental'):
            normalized[i] = 'incremental=incremental'
        elif arg in ('--extern', '-L'):
            if arg == '--extern' and args[i + 1] == 'proc_macro':
                continue  # Part of the host compiler, not an external library.
            name, path = args[i + 1].split('=', 1)
            relative = Path(path).relative_to(base)
            if arg == '-L' and name != 'dependency':
                # Cargo's native build scripts run in each checkout. Only
                # their per-unit static archives are regular, hashed inputs.
                if name != 'native' or len(relative.parts) != 3 or relative.name != 'out':
                    raise ValueError('unknown native library search path')
            if (arg == '--extern' and Path(path).suffix not in ('.rmeta', '.rlib') and
                    not reviewed_macro(Path(path), consumer, cargo)):
                raise ValueError('external compiler plugin')
            normalized[i + 1] = f'{name}={relative}'
    return normalized


def check_options(args):
    # Accept Cargo's normal code generation settings. A custom linker, extra
    # output or profile override may introduce inputs invisible in the depfile.
    supported = {'metadata', 'extra-filename', 'incremental', 'embed-bitcode',
                 'debuginfo', 'split-debuginfo', 'codegen-units', 'prefer-dynamic'}
    seen = set()
    for index, arg in enumerate(args):
        if arg == '-C':
            option = args[index + 1].split('=', 1)[0]
            if option not in supported or option in seen:
                raise ValueError('custom code generation options')
            seen.add(option)
        elif (arg.startswith(('-C', '--codegen', '--remap-path', '--sysroot', '--target', '-Z'))
              or (arg.startswith(('-l', '-L')) and len(arg) > 2)):
            raise ValueError('custom compiler configuration')


def compile_unit(args, link):
    # Cargo may start dependents as soon as metadata is ready. Forward rustc's
    # messages as they arrive, retaining the jobserver descriptors as well.
    import selectors
    messages = bytearray()
    with (
        subprocess.Popen(args, stderr=subprocess.PIPE, close_fds=False) as compiler,
        selectors.DefaultSelector() as events,
    ):
        events.register(compiler.stderr, selectors.EVENT_READ)
        if link and link.listener:
            events.register(link.listener, selectors.EVENT_READ)
        while True:
            ready, _ = events.select()[0]
            if ready.fileobj is not compiler.stderr:
                link.serve()
                continue
            data = os.read(ready.fd, 8192)
            if not data:
                break
            sys.stderr.buffer.write(data)
            sys.stderr.buffer.flush()
            messages.extend(data)
    return compiler.returncode, messages


def macro_args(args, library):
    # Apple's linker uses the absolute output as LC_ID_DYLIB by default.
    # Name only compiler plugins by filename at link time. The compiler still
    # loads them via --extern with an absolute path in the receiving tree.
    return [*args, '-C', f'link-arg=-Wl,-install_name,@rpath/{library.name}']


# These crates.io releases use OUT_DIR only to include this generated source.
# Recheck that assumption before adding a new release.
GENERATED = {
    ('serde_core', '1.0.229'): 'private.rs',
    ('serde', '1.0.229'): 'private.rs',
    ('rustversion', '1.0.23'): 'version.expr',
    ('tree-sitter', '0.25.10'): 'stdlib-symbols.txt',
    ('libsqlite3-sys', '0.36.0'): 'bindgen.rs',
}


class Unit:
    def __init__(self, args, env):
        check_options(args)
        self.env = env
        self.args = args
        self.settings = args
        self.location = str(Path.cwd())
        self.base = None
        self.generated = None
        self.symbols = None
        folder = Path(args[args.index('--out-dir') + 1])
        crate = args[args.index('--crate-name') + 1]
        suffixes = [a.split('=', 1)[1] for a in args if a.startswith('extra-filename=')]
        stem = crate + ''.join(suffixes)
        self.depfile = folder / (stem + '.d')
        self.files = {'program': folder / stem}
        test = '--test' in args and '--emit=dep-info,link' in args
        if test and 'CARGO' not in env:
            return
        try:
            self.prepare_movable(crate, stem, folder)
        except (ValueError, KeyError, IndexError):
            # Keep the original, location-specific test cache for native
            # dependencies and compiler plugins that cannot move safely.
            if not test:
                raise
            self.args = args.copy()
            self.settings = args.copy()
            self.base = None
            self.generated = None
            self.files = {'program': folder / stem}
            self.location = str(Path.cwd())
            self.prepare_program(True)

    def prepare_program(self, test):
        from warm_symbols import Symbols
        if 'split-debuginfo=unpacked' not in self.args or 'debuginfo=line-tables-only' not in self.args:
            raise ValueError('unsupported debug format')
        # Keep incremental compilation, but avoid hundreds of small objects
        # per test. Respect explicit Cargo profiles and RUSTFLAGS.
        if (test and 'incremental=incremental' in self.settings
                and not any('codegen-units=' in arg for arg in self.args)):
            extra = ['-C', 'codegen-units=16']
            self.args = [*self.args, *extra]
            self.settings.extend(extra)
        self.symbols = Symbols(self.files['program'], test, self.env)
        self.files = self.symbols.files
        # For movable units the linker runs both steps. Otherwise rustc would
        # strip even a finished executable, rewriting its entire private copy.
        if self.base:
            flags = ['-C', 'split-debuginfo=off']
        else:
            flags = ['-C', 'split-debuginfo=packed', '-C', 'strip=debuginfo']
        self.args = [*self.args, *flags]
        self.settings.extend(flags)

    def prepare_movable(self, crate, stem, folder):
        cwd = Path.cwd()
        manifest = Path(self.env['CARGO_MANIFEST_DIR'])
        local = cwd == Path(__file__).resolve().parents[1] and manifest.is_relative_to(cwd)
        cargo = Path(self.env.get('CARGO_HOME', Path.home() / '.cargo'))
        registry = manifest == cwd and cwd.is_relative_to(cargo / 'registry/src')
        if not local and not registry:
            raise ValueError('unknown source location')
        self.base = folder.parents[2]
        package = None
        if registry and cwd.parent.name.startswith('index.crates.io-'):
            package = (self.env['CARGO_PKG_NAME'], self.env['CARGO_PKG_VERSION'])
        self.settings = movable_args(self.args, folder, self.base, package, cargo, self.env['CARGO_PKG_NAME'])
        if local:
            self.location = None
        kind = 'test' if '--test' in self.args else self.args[self.args.index('--crate-type') + 1]
        if kind in ('lib', 'proc-macro') and package in GENERATED:
            out = Path(self.env['OUT_DIR'])
            if package[0] == 'tree-sitter' and (out / 'bindings.rs').exists():
                raise ValueError('custom tree-sitter bindings')
            self.generated = out / GENERATED[package]
            self.remap(out, Path('target') / out.relative_to(self.base.parents[1]))
        if kind == 'lib' and '--emit=dep-info,metadata,link' in self.args:
            self.files = {ext: folder / f'lib{stem}.{ext}' for ext in ('rlib', 'rmeta')}
            if local:
                self.remap(cwd, '.')
        elif kind == 'proc-macro' and registry and '--emit=dep-info,link' in self.args:
            library = folder / f'lib{stem}.dylib'
            self.args = macro_args(self.args, library)
            self.settings.extend(self.args[-2:])
            self.files = {'dylib': library}
        elif kind == 'bin' and crate == 'build_script_build' and '--emit=dep-info,link' in self.args:
            return
        elif local and kind in ('bin', 'test') and '--emit=dep-info,link' in self.args:
            self.remap(cwd, '.')
            self.prepare_program(kind == 'test')
        else:
            raise ValueError('unsupported compiler output')

    def remap(self, original, relative):
        self.args = [*self.args, '--remap-path-prefix', f'{original}={relative}']
        self.settings.extend(['--remap-path-prefix', str(relative)])

    def local_key(self, checksum):
        # Native or previously compiled dependencies can carry their old
        # absolute debug paths even when the new crate uses relative names.
        return key([checksum, str(Path.cwd()), self.args])

    def output_key(self, inputs, checksum, verified, receipt):
        if not self.base:
            return checksum
        local = self.location is None
        if local and any(Path(name).is_absolute() for name in inputs[0]):
            return self.local_key(checksum)
        if 'reused' in receipt:
            # The original publisher has already checked all these bytes for
            # paths. The linker verified them under this same group lock.
            return self.local_key(checksum) if receipt['local'] else checksum
        for label, file in self.files.items():
            if label == 'relocations':
                continue  # The native relocation header is localized on restore.
            # Use the bytes needed for the path check for publication and
            # downstream libraries as well. Any later change invalidates them.
            stamp = generation(file) if not self.symbols else None
            data = file.read_bytes()
            if stamp:
                verified[label] = [stamp, hashlib.sha256(data).hexdigest()]
            if os.fsencode(self.base) in data or (local and os.getcwdb() in data):
                trace(f'Rust local {self.depfile.stem}: {label} contains a build path')
                return self.local_key(checksum)
        return checksum

    def replay(self, record):
        old = record['folder']
        new = str(self.depfile.parent)
        depfile = record['depfile'].replace(old + '/', new + '/')
        if self.generated:
            # rustc escapes spaces on the input side, but not in environment
            # values or output paths. Cargo needs this tree's two real names.
            prior = Path(record['generated'])
            depfile = depfile.replace(str(prior).replace(' ', r'\ '), str(self.generated).replace(' ', r'\ '))
            depfile = depfile.replace('# env-dep:OUT_DIR=' + str(prior.parent),
                                      '# env-dep:OUT_DIR=' + str(self.generated.parent))
        self.depfile.write_text(depfile)
        # Match the most specific prefix first. A destination can itself
        # contain a source prefix, so never substitute a second time.
        messages = record['stderr']
        paths = [(old, new), (record['cwd'], str(Path.cwd()))]
        if self.generated:
            paths.append((str(prior.parent), str(self.generated.parent)))
        def escaped(path):
            return json.dumps(path + '/', ensure_ascii=False)[1:-1]
        changes = {escaped(a): escaped(b) for a, b in paths if a != b and escaped(a) in messages}
        if changes:
            import re
            pattern = '|'.join(map(re.escape, sorted(changes, key=len, reverse=True)))
            messages = re.sub(pattern, lambda match: changes[match[0]], messages)
        sys.stderr.write(messages)


class Build:
    """One rustc request, with its input checks held until the compiler exits."""

    def __init__(self, args, env, batch=None):
        if '--out-dir' not in args or '-o' in args:
            raise ValueError('unsupported rustc invocation')
        self.batch = batch
        self.unit = unit = Unit(args, env)
        root = batch.root if batch is not None else cache_root('rust')
        compiler = compiler_identity(root, args[0], env, batch)
        environment = {k: env.get(k) for k in ('SDKROOT', 'MACOSX_DEPLOYMENT_TARGET',
                                               'DEVELOPER_DIR', 'TOOLCHAINS', 'LIBRARY_PATH',
                                               'SOURCE_DATE_EPOCH', 'PATH')}
        self.group = root / key([unit.location, compiler, unit.settings, environment])
        self.apple = compiler[1]['apple']
        self.index = profile_index(root, unit.depfile.parent)
        self.link = None

    def restore(self, scope):
        # Published files are immutable and a repair swaps the entire entry.
        # A reader verifies every clone against its own copy of the record,
        # so it can run while another reader or another revision is compiling.
        if self.group.is_dir():
            try:
                with read_turn(self.group):
                    if self.try_read():
                        return True
            except FileNotFoundError:
                pass  # A detached entry is a miss. Recheck as a writer.
        # Recheck after taking the writer's turn. Both sources and published
        # results may have changed. In a batch the Cargo child waits for a
        # busy key and submits the original request again after release.
        scope.enter_context(turn(self.group, wait=self.batch is None))
        return self.try_read()

    def command(self, scope):
        # Package symbols while all of rustc's temporary objects still exist.
        unit = self.unit
        if unit.symbols and unit.base:
            from warm_link import Link
            client = unit.env.get('AIGIT_WARM_CLIENT') if self.batch is None else None
            self.link = Link(scope, self.group, unit, self.links, self.stamps, client, self.apple)
            return [*unit.args, '-C', f'linker={self.link.command}']
        return unit.args

    def try_read(self):
        unit = self.unit
        self.started = time.time_ns()
        self.digests = {}
        paths = libraries(unit.args, unit.generated)
        before = time.monotonic_ns()
        self.links, self.stamps = link_inputs(self.index, paths, self.started, unit.base, self.batch)
        match = lookup(self.group, unit, self.links, self.started, self.digests)
        trace(f'verify_ns={time.monotonic_ns() - before}')
        if not match:
            return False
        directory, record = match
        try:
            if unit.symbols:
                unit.symbols.restore(directory, record)
            else:
                verified = restore(directory, record, unit.files)
                if 'program' not in unit.files:
                    if self.batch is not None:
                        self.batch.libraries.setdefault(self.index, {}).update(verified)
                    else:
                        remember_libraries(self.index, verified)
            unit.replay(record)
            trace(f'Rust hit {unit.depfile.stem}')
            return True
        except RUST_ERRORS as error:
            trace(f'Rust restore: {error}')
            return False

    def save(self, messages, cost_ns):
        unit = self.unit
        try:
            if unit.symbols:
                unit.symbols.built()
            deps = unit.depfile.read_text()
            inputs = dependencies(deps, unit.generated)
            checksum = fingerprint(inputs, self.links, self.started, self.digests, unit, self.group.parent)
            if self.stamps.keys() != libraries(unit.args, unit.generated):
                raise ValueError('library set changed during compilation')
            verify_libraries(self.stamps, self.started)
            if any(path.stat().st_mtime_ns < self.started for path in unit.files.values()):
                raise ValueError('compiler output predates invocation')
            verified = {}
            receipt = self.link.receipt() if self.link else {}
            destination = unit.output_key(inputs, checksum, verified, receipt)
            record = dict(depfile=deps, stderr=messages.decode(), folder=str(unit.depfile.parent),
                          cwd=str(Path.cwd()), generated=str(unit.generated) if unit.generated else None)
            if receipt:
                # Measure disjoint portions of this invocation. A source hit
                # needs both the revision record and its linked program.
                cost_ns = max(0, cost_ns - receipt.get('link_ns', 0))
                record['shared'] = self.link.save(receipt, unit, destination != checksum)
                publish(self.group / destination, {}, record, lock='group', cost_ns=cost_ns)
            else:
                hint = self.group / 'last' if unit.symbols else None
                publish(self.group / destination, unit.files, record, hint, verified=verified,
                        lock='group', cost_ns=cost_ns)
            if self.batch is not None and verified and 'program' not in unit.files:
                memo = self.batch.libraries.setdefault(self.index, {})
                memo.update({str(unit.files[label]): pair for label, pair in verified.items()})
            index = self.group / (key(inputs) + '.json')
            if not index.exists():
                remember(index, inputs)
            trace(f'Rust saved {unit.depfile.stem}')
        except RUST_ERRORS as error:
            trace(f'Rust save: {error}')


def rust_build(args):
    with ExitStack() as scope:
        try:
            build = Build(args, os.environ)
            if build.restore(scope):
                return 0
            command = build.command(scope)
        except RUST_ERRORS as error:
            trace(f'Rust bypass: {error}')
            return None
        start = time.monotonic_ns()
        status, messages = compile_unit(command, build.link)
        if status == 0:
            build.save(messages, time.monotonic_ns() - start)
        return status


if __name__ == '__main__':
    status = rust_build(sys.argv[1:])
    if status is None:
        os.execvp(sys.argv[1], sys.argv[1:])
    sys.exit(status if status >= 0 else 128 - status)
