"""Identify the compiler and the tools actually selected on this Mac."""

import json
import os
from pathlib import Path
import shutil
import subprocess

from warm import digest, generation, key, remember, turn


def apple_tools(env):
    # The /usr/bin tools can all be the same dispatcher. The selected Xcode,
    # its SDK and even a tool at the same pathname may change between builds.
    def lookup(*args):
        return subprocess.Popen(['/usr/bin/xcrun', *args], text=True, env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    with lookup('--find', 'cc') as compiler, lookup('--show-sdk-path') as sdk:
        return Path(probe_output(compiler).rstrip('\n')), Path(probe_output(sdk).rstrip('\n'))


def probe_output(child):
    output, _ = child.communicate()
    if child.returncode:
        raise subprocess.CalledProcessError(child.returncode, child.args)
    return output


def defaults(env):
    return not any(env.get(k) for k in ('DEVELOPER_DIR', 'TOOLCHAINS', 'SDKROOT'))


def tools(env, selected, executable):
    compiler, sdk = selected if selected and defaults(env) else apple_tools(env)
    paths = {compiler, sdk / 'SDKSettings.json'}
    rustc = shutil.which(executable, path=env.get('PATH'))
    if rustc:
        binary = Path(rustc).resolve()
        paths.add(binary)
        # rustc prepends its own host bin directory to PATH before linking.
        # A direct installation can change this tool without changing PATH.
        paths.update(binary.parent.parent.glob('lib/rustlib/*/bin/rust-objcopy'))
        paths.update(binary.parent.parent.glob('lib/librustc_driver-*.dylib'))
    for name in ('cc', 'ld', 'dsymutil', 'strip', 'rust-objcopy'):
        command = shutil.which(name, path=env.get('PATH'))
        if command:
            paths.add(Path(command))
        installed = compiler.parent / name
        if installed.is_file():
            paths.add(installed)
    for library in ('System', 'c', 'm', 'iconv'):
        stub = sdk / 'usr/lib' / f'lib{library}.tbd'
        if stub.is_file():
            paths.add(stub)
    stamps = {str(p): generation(p) or digest(p) for p in paths}
    return {'apple': [str(compiler), str(sdk)], 'stamps': stamps}


def compiler_identity(root, executable, env, batch):
    def probe():
        # Compiler startup and locating the native tools are independent.
        with subprocess.Popen([executable, '-Vv'], text=True, close_fds=False,
                              stdout=subprocess.PIPE, env=env) as compiler:
            selected = tools(env, batch.apple if batch else None, executable)
            return [probe_output(compiler), selected]

    # A compiler is fixed for one Cargo invocation. A later invocation must
    # probe again even if the command and toolchain name are unchanged.
    run = env.pop('AIGIT_WARM_CARGO_RUN', None)
    if not run or executable != 'rustc' or (batch is None and 'CARGO' not in env):
        return probe()
    scope = [str(Path(__file__).parent), env.get('PATH'), env.get('RUSTUP_TOOLCHAIN'),
             env.get('DEVELOPER_DIR'), env.get('TOOLCHAINS'), env.get('SDKROOT')]
    slot = root / 'compiler' / key(scope)
    if batch is not None:
        if slot not in batch.versions:
            batch.versions[slot] = probe()
        return batch.versions[slot]
    run = [run, os.getppid()]
    with turn(slot):
        if slot.exists():
            saved = json.loads(slot.read_bytes())
            if saved[0] == run:
                return saved[1]
        identity = probe()
        remember(slot, [run, identity])
        return identity
