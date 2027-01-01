"""Reuse a native link after rustc has produced the same object files."""

import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from warm import CACHE_ERRORS, digest, generation, key, publish, restore, same_contents, trace
from warm_channel import request, send
from warm_symbols import localize
from warm_tools import defaults


class Link:
    def __init__(self, scope, group, unit, links, stamps, client, apple):
        import shlex

        # Only rustc for this one unit sees the temporary linker. Do not
        # redirect PATH, change what macros see, or intercept other builds.
        scratch = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        self.result = scratch / 'receipt'
        self.command = scratch / 'cc'
        self.location = unit.local_key('link')
        self.links = group / 'links'
        libraries = {}
        for path, stamp in stamps.items():
            if path.suffix in ('.rlib', '.a'):
                name = str(path.relative_to(unit.base))
                libraries[str(path)] = [name, stamp, links[name]]
        files = {k: str(v) for k, v in unit.files.items()}
        self.inputs = [str(group), files, libraries, self.location, apple]
        self.listener = None
        self.completed = {}
        # On a single edit the rustc worker can serve the linker itself. In
        # a batch, keep the coordinator free to serve other compiler requests.
        if client:
            server = scope.enter_context(socket.socket(socket.AF_UNIX))
            try:
                server.bind(str(scratch / 'link'))
                server.listen()
                self.listener = server
            except OSError as error:
                trace(f'Rust link socket: {error}')
        if self.listener:
            command = shlex.join([client, 'rust-link', self.listener.getsockname()])
        else:
            file = scratch / 'inputs'
            file.write_text(json.dumps(self.inputs))
            command = shlex.join([sys.executable, '-SB', __file__, str(file)])
        self.command.write_text('#!/bin/sh\nexec ' + command + ' "$@"\n')
        self.command.chmod(0o700)

    def serve(self):
        with self.listener.accept()[0] as stream:
            try:
                cwd, _, args, env = request(stream)
                status, out, err, self.completed = execute(args, self.inputs, cwd, env)
                send(stream, bytes([status]) + len(out).to_bytes(8, 'big') + out + err)
            except (OSError, ValueError) as error:
                # The linker may have been interrupted. Keep draining stderr
                # so rustc can report its original failure to Cargo.
                self.completed = {}
                trace(f'Rust link channel: {error}')

    def receipt(self):
        if self.listener:
            return self.completed
        if self.result.is_file():
            return json.loads(self.result.read_bytes())
        return {}

    def save(self, receipt, unit, local):
        # The group lock covers both tables. Publish the complete link before
        # any source revision can reference it. Repair replaces that one link.
        if receipt.get('reused'):
            trace('Rust link hit')
        else:
            if local:
                receipt['link'] = key([self.location, receipt['link']])
            receipt['folder'] = str(unit.depfile.parent)
            cost_ns = receipt.pop('link_ns')
            publish(self.links / receipt['link'], unit.files, receipt, self.links / 'last',
                    lock='group', cost_ns=cost_ns)
        return receipt['link']


def library_input(path, libraries):
    stamp = generation(path)
    if str(path) in libraries:
        name, saved, checksum = libraries[str(path)]
        return [name, checksum if same_contents(saved, stamp) else digest(path)]
    return [str(path), stamp or digest(path)]


def link_key(args, output, libraries):
    # The parent already verified the workspace libraries. Use their relative
    # names and contents, but keep the exact paths of the compiler's own libs.
    # Keep argument order. Only rustc's temporary names vary on clean rebuilds.
    inputs = []
    arguments = iter(args)
    for arg in arguments:
        if arg.endswith('.o'):
            file = Path(arg)
            if (file.name == 'symbols.o' and file.parent.parent == output.parent
                    and file.parent.name.startswith('rustc')):
                name = file.name
            elif file.parent == output.parent and file.name.endswith('.rcgu.o'):
                name = re.sub(r'\.[a-z0-9]{7}\.rcgu\.o$', '.rcgu.o', file.name)
            else:
                return None
            inputs.append([name, digest(file)])
        elif arg.endswith('.rlib'):
            inputs.append(library_input(Path(arg), libraries))
        elif arg == '-L':
            # Only the already checked static archives of a per-unit
            # directory. Preserve search order as well as file contents.
            folder = Path(next(arguments, ''))
            archives = sorted(folder.glob('*.a'))
            if not archives or any(str(file) not in libraries for file in archives):
                return None
            inputs.append(['-L', [library_input(file, libraries) for file in archives]])
        elif arg == str(output):
            inputs.append(output.name)
        elif arg in ('-arch', 'arm64', 'x86_64', '-o', '-nodefaultlibs', '-Wl,-dead_strip'):
            inputs.append(arg)
        elif arg.startswith('-mmacosx-version-min=') or arg in ('-liconv', '-lSystem', '-lc', '-lm'):
            inputs.append(arg)
        else:
            return None
    return key(inputs)


class Tools:
    """Preserve the linker's own environment, status and diagnostic streams."""

    def __init__(self, cwd, env):
        self.cwd = cwd
        self.env = env
        self.stdout = bytearray()
        self.stderr = bytearray()

    def collect(self, result):
        self.stdout.extend(result.stdout)
        self.stderr.extend(result.stderr)
        result.check_returncode()
        return result

    def run(self, args, apple):
        # Avoid another xcrun lookup for the very same default tools already
        # identified by this build. Preserve a custom PATH or explicit SDK.
        env = self.env
        if defaults(env) and shutil.which(args[0], path=env.get('PATH')) == '/usr/bin/' + args[0]:
            compiler, sdk = apple
            tool = Path(compiler).with_name(args[0])
            if os.access(tool, os.X_OK):
                args = [tool, *args[1:]]
                env = dict(env, SDKROOT=sdk)
        return self.collect(subprocess.run(args, cwd=self.cwd, env=env, capture_output=True))

    def package(self, output, apple):
        # Both tools read the complete, unstripped executable. Keep the output
        # basename: the Mach-O signature depends on it. Only replace the original
        # after both readers have finished and both commands have succeeded.
        debug = ['dsymutil', str(output)]
        if not shutil.which('rust-objcopy', path=self.env.get('PATH')):
            return self.run(debug, apple), self.run(['strip', '-S', str(output)], apple)
        with tempfile.TemporaryDirectory(dir=output.parent) as name:
            private = Path(name) / output.name
            strip = ['rust-objcopy', '--strip-debug', str(output), str(private)]
            with subprocess.Popen(strip, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  cwd=self.cwd, env=self.env) as child:
                try:
                    symbols = self.run(debug, apple)
                finally:
                    stdout, stderr = child.communicate()
            stripped = self.collect(subprocess.CompletedProcess(strip, child.returncode, stdout, stderr))
            private.replace(output)
            return symbols, stripped


def diagnostics(args, output):
    # Preserve the linker's exact output, including warnings rustc may choose
    # to suppress. File arguments can change names on the next invocation.
    text = os.fsdecode(output)
    paths = [(i, arg) for i, arg in enumerate(args) if os.path.isabs(arg) and arg in text]
    return text, paths


def replay(args, saved):
    text, paths = saved
    if paths:
        names = {old: args[i] for i, old in paths}
        pattern = '|'.join(map(re.escape, sorted(names, key=len, reverse=True)))
        text = re.sub(pattern, lambda match: names[match[0]], text)
    return os.fsencode(text)


def link(args, inputs, tools):
    # The parent holds the group lock through publication. Several revisions
    # of the sources may have produced exactly the same downstream inputs.
    group, files, libraries, location, apple = inputs
    group = Path(group)
    files = {label: Path(path) for label, path in files.items()}
    output = files['program']

    def prepare(pending, record):
        old = Path(record['folder']) / output.name
        if old != output:
            localize(pending / 'relocations', old, output)

    checksum = None
    receipt = {}
    try:
        if args[args.index('-o') + 1] == str(output):
            checksum = link_key(args, output, libraries)
        if checksum:
            # A library from a pre-existing target can still carry its original
            # absolute debug paths. Such links only qualify at that location.
            for identity in (checksum, key([location, checksum])):
                candidate = group / 'links' / identity
                if candidate.is_dir():
                    record = json.loads((candidate / 'record.json').read_bytes())
                    if record.get('link') == identity:
                        warnings = replay(args, record.get('link_output', ['', []]))
                        restore(candidate, record, files, prepare)
                        tools.stderr.extend(warnings)
                        receipt = dict(reused=True, local=identity != checksum, link=identity)
                        break
    except CACHE_ERRORS as error:
        trace(f'Rust link: {error}')
    if not receipt:
        start = time.monotonic_ns()
        linked = tools.run(['cc', *args], apple)
        # rustc puts its own tools first on PATH. Collect the source-level
        # symbols, then remove the absolute object paths from the executable.
        # A hit already includes the result of both steps.
        debug, stripped = tools.package(output, apple)
        if linked.stdout or stripped.stdout or stripped.stderr or debug.stdout or debug.stderr:
            return
        if checksum:
            receipt = dict(link=checksum, link_ns=time.monotonic_ns() - start,
                           link_output=diagnostics(args, linked.stderr))
    return receipt


def execute(args, inputs, cwd, env):
    tools = Tools(cwd, env)
    try:
        receipt = link(args, inputs, tools)
        return 0, tools.stdout, tools.stderr, receipt or {}
    except subprocess.CalledProcessError as error:
        status = error.returncode
        return status if status >= 0 else 128 - status, tools.stdout, tools.stderr, {}
    except OSError as error:
        tools.stderr.extend(os.fsencode(str(error) + '\n'))
        return 1, tools.stdout, tools.stderr, {}


if __name__ == '__main__':
    # rustc interprets any linker stderr (including optional cache traces)
    # as a linker warning. Only forward the real tools' diagnostics here.
    os.environ.pop('AIGIT_WARM_TRACE', None)
    file = Path(sys.argv[1])
    code, stdout, stderr, result = execute(sys.argv[2:], json.loads(file.read_bytes()), os.getcwd(), os.environ)
    sys.stdout.buffer.write(stdout)
    sys.stderr.buffer.write(stderr)
    if result:
        try:
            file.with_name('receipt').write_text(json.dumps(result))
        except OSError as error:
            trace(f'Rust link receipt: {error}')
    sys.exit(code)
