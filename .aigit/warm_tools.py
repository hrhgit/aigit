"""Identify the compiler and every native tool it selects on this machine.

Each platform module offers the same names. A new one (e.g. for Windows) needs
only its own tools, library suffix and debug format. Storage is shared.
"""

import json
import os
from pathlib import Path
import subprocess
import sys

from warm import key, remember, turn

if sys.platform == 'darwin':
    import warm_apple as native
else:
    import warm_gnu as native


def is_rustc(executable):
    # A Cargo from rustup names the compiler by its full path.
    return Path(executable).name == 'rustc'


def compiler_identity(root, executable, env, batch):
    def probe():
        # Compiler startup and locating the native tools are independent.
        with subprocess.Popen([executable, '-Vv'], text=True, close_fds=False,
                              stdout=subprocess.PIPE, env=env) as compiler:
            selected = native.tools(env, batch.native if batch else None, executable)
            version, _ = compiler.communicate()
            if compiler.returncode:
                raise subprocess.CalledProcessError(compiler.returncode, compiler.args)
            return [version, selected]

    # A compiler is fixed for one Cargo invocation. A later invocation must
    # probe again even if the command and toolchain name are unchanged.
    run = env.pop('AIGIT_WARM_CARGO_RUN', None)
    if not run or not is_rustc(executable) or (batch is None and 'CARGO' not in env):
        return probe()
    scope = [str(Path(__file__).parent), executable, env.get('PATH'), env.get('RUSTUP_TOOLCHAIN'),
             {name: env.get(name) for name in native.ENVIRONMENT}]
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
