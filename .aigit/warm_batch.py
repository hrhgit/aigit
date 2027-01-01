"""One coordinator for the duration of a Cargo command with an empty target."""

import os
import sys

if sys.version_info < (3, 11):
    os.execvp(sys.argv[1], sys.argv[1:])

from contextlib import ExitStack, chdir, closing, redirect_stderr
import hashlib
import io
from pathlib import Path
import selectors
import signal
import socket
import subprocess
import tempfile

from warm import cache_root, digest, publish, share_output, trace, turn
from warm_channel import receive, request, send
from warm_rust import Build, RUST_ERRORS, profile_index, remember_libraries
from warm_tools import compiler_identity, is_rustc, native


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
        # Cargo runs this file directly, so it must not be cleaned under it.
        publish(directory, {'program': path}, None, lock=None)
        return str(client)


class Batch:
    def __init__(self, cargo, selected):
        self.cargo = cargo
        self.native = selected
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

    def start(self, stream, events):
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
            if parent != self.cargo or not is_rustc(args[0]):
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
            send(stream, b'C' + b'\0'.join(map(os.fsencode, command)))
            events.register(stream, selectors.EVENT_READ)
            self.pending[stream] = scope.pop_all(), cwd, build

    def finish(self, stream, events):
        events.unregister(stream)
        scope, cwd, build = self.pending.pop(stream)
        with scope, chdir(cwd):
            reply = receive(stream)
            if reply is not None and len(reply) >= 8:
                build.save(reply[8:], int.from_bytes(reply[:8], 'big'))


def listen(listener, cargo, selected):
    # Observe both compiler completions and Cargo itself. No polling, even
    # when there are no compiler invocations or the command is interrupted.
    alarm, bell = socket.socketpair()
    with alarm, bell, selectors.DefaultSelector() as events, closing(Batch(cargo.pid, selected)) as batch:
        alarm.setblocking(False)
        bell.setblocking(False)
        # The exit of any child writes one byte. Look at Cargo after each one.
        signal.set_wakeup_fd(bell.fileno(), warn_on_full_buffer=False)
        signal.signal(signal.SIGCHLD, lambda signum, frame: None)
        events.register(alarm, selectors.EVENT_READ)
        events.register(listener, selectors.EVENT_READ)
        try:
            while cargo.poll() is None:
                for ready, _ in events.select():
                    if ready.fileobj is alarm:
                        alarm.recv(4096)
                        continue
                    try:
                        if ready.fileobj is listener:
                            batch.start(listener.accept()[0], events)
                        else:
                            batch.finish(ready.fileobj, events)
                    except RUST_ERRORS as error:
                        trace(f'Rust batch: {error}')
        finally:
            signal.set_wakeup_fd(-1)


def run(args):
    with tempfile.TemporaryDirectory() as scratch, socket.socket(socket.AF_UNIX) as listener:
        path = str(Path(scratch) / 'build')
        try:
            listener.bind(path)
            listener.listen()
            selected = native.probe(os.environ)
            client = prepare_client(Path(scratch) / 'client')
        except RUST_ERRORS as error:
            trace(f'Rust batch unavailable: {error}')
            return subprocess.call(args, close_fds=False)
        env = dict(os.environ, AIGIT_WARM_SOCKET=path, AIGIT_WARM_CLIENT=client,
                   AIGIT_WARM_WORKER=os.environ['RUSTC_WRAPPER'], RUSTC_WRAPPER=client,
                   **native.exports(selected))
        with subprocess.Popen(args, env=env, close_fds=False) as cargo:
            for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM, signal.SIGQUIT):
                signal.signal(sig, lambda signum, frame: cargo.send_signal(signum))
            try:
                listen(listener, cargo, selected)
            except OSError as error:
                trace(f'Rust batch stopped: {error}')
            finally:
                # Let all queued clients use the ordinary wrapper before waiting.
                listener.close()
            return cargo.wait()


if __name__ == '__main__':
    status = run(sys.argv[1:])
    sys.exit(status if status >= 0 else 128 - status)
