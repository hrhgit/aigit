"""One coordinator for the duration of a Cargo command with an empty target."""

import os
import sys

if sys.version_info < (3, 11):
    os.execvp(sys.argv[1], sys.argv[1:])

from contextlib import ExitStack, chdir, closing, redirect_stderr
import hashlib
import io
from pathlib import Path
import select
import signal
import socket
import subprocess
import tempfile

from warm import cache_root, digest, publish, share_output, trace, turn
from warm_channel import receive, request, send
from warm_rust import Build, RUST_ERRORS, profile_index, remember_libraries
from warm_tools import apple_tools, compiler_identity, defaults


def prepare_client(path):
    # Keep the same verified wrapper path on the next invocation. A new path
    # invalidates Cargo's own compiler probes even with an unchanged target.
    source = Path(__file__).with_name('warm_client.rs').read_bytes()
    directory = cache_root('rust-client') / os.uname().machine / hashlib.sha256(source).hexdigest()
    client = directory / 'program'
    with turn(directory):
        if os.access(client, os.X_OK):
            try:
                if digest(client) == (directory / 'checksum').read_text().strip():
                    return str(client)
            except RUST_ERRORS as error:
                trace(f'Rust client: {error}')
        subprocess.run(['rustc', '--crate-name', 'aigit_warm_client', '--edition=2021',
                        '-C', 'strip=symbols', '-o', path, '-'], input=source,
                       stderr=subprocess.PIPE, check=True)
        publish(directory, {'program': path}, None)
        return str(client)


class Batch:
    def __init__(self, cargo, apple):
        self.cargo = cargo
        self.apple = apple
        self.root = cache_root('rust')
        self.versions = {}
        self.libraries = {}
        self.pending = {}

    def close(self):
        for scope, *_ in self.pending.values():
            scope.close()
        for index, verified in self.libraries.items():
            try:
                remember_libraries(index, verified)
            except RUST_ERRORS as error:
                trace(f'Rust library index: {error}')

    def start(self, stream, queue):
        with ExitStack() as scope:
            scope.enter_context(stream)
            cwd, parent, args, env = request(stream)
            if len(args) == 2 and args[0] == 'share':
                output = Path(args[1])
                if (output.is_absolute() and output.parent == Path(env['OUT_DIR'])
                        and output.suffix == '.a'):
                    # Only the archive is a later rustc input.
                    pair = share_output(self.root.parent / 'native', output)
                    if pair:
                        index = profile_index(self.root, output.parent)
                        self.libraries.setdefault(index, {})[str(output)] = pair
                    for file in output.parent.glob('*.o'):
                        if file.is_file():
                            share_output(self.root.parent / 'native', file)
                send(stream, b'')
                return
            if parent != self.cargo or args[0] != 'rustc':
                return
            with chdir(cwd), redirect_stderr(io.StringIO()) as messages:
                if args[1:] in (['-vV'], ['-Vv']):
                    version, _ = compiler_identity(self.root, args[0], env, self)
                    send(stream, b'V' + version.encode())
                    return
                build = Build(args, env, self)
                try:
                    restored = build.restore(scope)
                except BlockingIOError:
                    # Wait in the Cargo child. Blocking the coordinator here
                    # would prevent it from publishing other finished units.
                    send(stream, b'W' + os.fsencode(build.group.with_suffix('.lock')))
                    return
                if restored:
                    trace('Rust batch')
                    send(stream, b'H' + os.fsencode(messages.getvalue()))
                    return
                command = build.command(scope)
            sys.stderr.write(messages.getvalue())
            # The worker compiles with Cargo's file descriptors and reports
            # success on this stream. Keep just its lock and connection alive.
            fd = stream.fileno()
            queue.control([select.kevent(fd, flags=select.KQ_EV_ADD)], 0, 0)
            send(stream, b'C' + b'\0'.join(map(os.fsencode, command)))
            self.pending[fd] = scope.pop_all(), stream, cwd, build

    def finish(self, fd):
        scope, stream, cwd, build = self.pending.pop(fd)
        with scope, chdir(cwd):
            reply = receive(stream)
            if reply is not None and len(reply) >= 8:
                build.save(reply[8:], int.from_bytes(reply[:8], 'big'))


def listen(listener, cargo, apple):
    # Observe both compiler completions and Cargo itself. No polling, even
    # when there are no compiler invocations or the command is interrupted.
    changes = [select.kevent(cargo.pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                             fflags=select.KQ_NOTE_EXIT),
               select.kevent(listener.fileno(), flags=select.KQ_EV_ADD)]
    with closing(select.kqueue()) as queue, closing(Batch(cargo.pid, apple)) as batch:
        while cargo.poll() is None:
            event, = queue.control(changes, 1, None)
            if event.filter == select.KQ_FILTER_PROC:
                break
            changes = []
            try:
                if event.ident == listener.fileno():
                    batch.start(listener.accept()[0], queue)
                else:
                    batch.finish(event.ident)
            except RUST_ERRORS as error:
                trace(f'Rust batch: {error}')


def run(args):
    with tempfile.TemporaryDirectory() as scratch, socket.socket(socket.AF_UNIX) as listener:
        path = str(Path(scratch) / 'build')
        try:
            listener.bind(path)
            listener.listen()
            apple = apple_tools(os.environ) if defaults(os.environ) else None
            client = prepare_client(Path(scratch) / 'client')
        except RUST_ERRORS as error:
            trace(f'Rust batch unavailable: {error}')
            return subprocess.call(args, close_fds=False)
        env = dict(os.environ, AIGIT_WARM_SOCKET=path, AIGIT_WARM_CLIENT=client,
                   AIGIT_WARM_WORKER=os.environ['RUSTC_WRAPPER'], RUSTC_WRAPPER=client)
        if apple:
            env['AIGIT_WARM_CC'], env['AIGIT_WARM_SDK'] = map(str, apple)
        with subprocess.Popen(args, env=env, close_fds=False) as cargo:
            for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM, signal.SIGQUIT):
                signal.signal(sig, lambda signum, frame: cargo.send_signal(signum))
            try:
                listen(listener, cargo, apple)
            except OSError as error:
                trace(f'Rust batch stopped: {error}')
            finally:
                # Let all queued clients use the ordinary wrapper before waiting.
                listener.close()
            return cargo.wait()


if __name__ == '__main__':
    status = run(sys.argv[1:])
    sys.exit(status if status >= 0 else 128 - status)
