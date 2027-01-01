"""Apple's compiler, linker and debug information, as selected on this Mac."""

import os
from pathlib import Path
import shutil
import subprocess

from warm_files import digest, generation

ENVIRONMENT = ('SDKROOT', 'MACOSX_DEPLOYMENT_TARGET', 'DEVELOPER_DIR', 'TOOLCHAINS',
               'LIBRARY_PATH', 'SOURCE_DATE_EPOCH', 'PATH')
LIBRARY = '.dylib'


def apple_tools(env):
    # The /usr/bin tools can all be the same dispatcher. The selected Xcode,
    # its SDK and even a tool at the same pathname may change between builds.
    def lookup(*args):
        return subprocess.Popen(['/usr/bin/xcrun', *args], text=True, env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def output(child):
        text, _ = child.communicate()
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, child.args)
        return text.rstrip('\n')

    with lookup('--find', 'cc') as compiler, lookup('--show-sdk-path') as sdk:
        return Path(output(compiler)), Path(output(sdk))


def defaults(env):
    return not any(env.get(k) for k in ('DEVELOPER_DIR', 'TOOLCHAINS', 'SDKROOT'))


def probe(env):
    # One lookup for all tools called by a batch.
    return apple_tools(env) if defaults(env) else None


def exports(selected):
    if not selected:
        return {}
    compiler, sdk = selected
    return {'AIGIT_WARM_CC': str(compiler), 'AIGIT_WARM_SDK': str(sdk)}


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
    return {'selected': [str(compiler), str(sdk)], 'stamps': stamps}


def plugin_args(library):
    # Apple's linker uses the absolute output as LC_ID_DYLIB by default.
    # Name only compiler plugins by filename at link time. The compiler still
    # loads them via --extern with an absolute path in the receiving tree.
    return ['-C', f'link-arg=-Wl,-install_name,@rpath/{library.name}']


def program(unit, test):
    # Package the debug information beside the program, with relative names.
    # The result also selects warm_link.py for the link step itself.
    from warm_symbols import Symbols
    if 'split-debuginfo=unpacked' not in unit.args or 'debuginfo=line-tables-only' not in unit.args:
        raise ValueError('unsupported debug format')
    # Keep incremental compilation, but avoid hundreds of small objects
    # per test. Respect explicit Cargo profiles and RUSTFLAGS.
    if (test and 'incremental=incremental' in unit.settings
            and not any('codegen-units=' in arg for arg in unit.args)):
        unit.add('-C', 'codegen-units=16')
    symbols = Symbols(unit.files['program'], test, unit.env)
    unit.files = symbols.files
    # For movable units the linker runs both steps. Otherwise rustc would
    # strip even a finished executable, rewriting its entire private copy.
    if unit.base:
        unit.add('-C', 'split-debuginfo=off')
    else:
        unit.add('-C', 'split-debuginfo=packed', '-C', 'strip=debuginfo')
    return symbols


def go_link(config, env):
    # Apple's Go programs use cgo only on request. Then external linking can
    # depend on C tools and libraries which Go's identifier does not cover.
    raise ValueError('cgo program')
