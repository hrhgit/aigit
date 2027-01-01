"""The C compiler, linker and system libraries selected on Linux.

Programs carry their own debug information here, so there is no separate
packaging step: a finished program is a single file.
"""

import os
from pathlib import Path
import shlex
import shutil
import subprocess

from warm_files import digest, generation

# PATH is absent on purpose. Agent sessions each prepend directories of their
# own, and everything a build finds through it is identified below.
ENVIRONMENT = ('LIBRARY_PATH', 'COMPILER_PATH', 'GCC_EXEC_PREFIX', 'LD_RUN_PATH', 'SOURCE_DATE_EPOCH')
LIBRARY = '.so'
SYSTEM_LIBRARIES = ('c', 'm', 'rt', 'dl', 'pthread', 'util', 'gcc', 'gcc_s', 'gcc_eh', 'c_nonshared')


def probe(env):
    return None


def exports(selected):
    return {}


def stamped(paths):
    return {str(p): generation(p) or digest(p) for p in sorted(paths)}


def c_tools(env):
    # A dry run names every program, start file and library directory that a
    # build with this compiler uses, in a single process.
    compiler = shutil.which('cc', path=env.get('PATH'))
    if not compiler:
        raise ValueError('no C compiler')
    plan = subprocess.run([compiler, '-###', '-x', 'c', '-o', '/dev/null', '/dev/null'],
                          env=env, text=True, check=True, stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE).stderr
    paths = {Path(compiler).resolve()}
    programs = [env.get('PATH', '')]
    folders = []
    for line in plan.splitlines():
        if line.startswith('COMPILER_PATH='):
            programs.insert(0, line.split('=', 1)[1])
        if not line.startswith(' '):
            continue
        name, *args = shlex.split(line)
        tool = shutil.which(name, path=os.pathsep.join(programs))
        if tool:
            paths.add(Path(tool).resolve())
        folders += [Path(arg[2:]) for arg in args if arg.startswith('-L')]
        paths.update(Path(arg) for arg in args if arg.startswith('/') and arg.endswith('.o')
                     and not arg.startswith('/tmp/') and os.path.isfile(arg))
    for name in ('ld', 'as'):
        tool = shutil.which(name, path=os.pathsep.join(programs))
        if tool:
            paths.add(Path(tool).resolve())
    found = False
    for name in SYSTEM_LIBRARIES:
        for pattern in (f'lib{name}.so', f'lib{name}.a', f'lib{name}.so.[0-9]*'):
            for folder in dict.fromkeys(folders):
                matches = [p for p in folder.glob(pattern) if p.is_file()]
                if matches:
                    found = found or name == 'c'
                    paths.update(p.resolve() for p in matches)
                    break
    if not found:
        raise ValueError('unknown C library')
    return stamped(paths)


def tools(env, selected, executable):
    stamps = c_tools(env)
    rustc = shutil.which(executable, path=env.get('PATH'))
    if rustc:
        binary = Path(rustc).resolve()
        root = binary.parent.parent / 'lib'
        # rustc brings its own linker for some targets. rustup's proxy has no
        # such files next to it. The printed version identifies that toolchain.
        stamps |= stamped({binary, *root.glob('librustc_driver-*.so'),
                           *root.glob('rustlib/*/bin/rust-lld')})
    return {'stamps': stamps}


def plugin_args(library):
    return []


def program(unit, test):
    if any(arg.startswith('split-debuginfo=') and arg != 'split-debuginfo=off' for arg in unit.args):
        raise ValueError('separate debug files')
    return None


def go_link(config, env):
    # With a C compiler around, even net and os/user from the standard library
    # use cgo. Go links those itself but takes helpers from libgcc. Packages
    # elsewhere can name any library, which only the compiled package shows.
    for line in config.splitlines():
        name, _, file = line.removeprefix('packagefile ').partition('=')
        if line.startswith('packagefile ') and '.' in name.split('/')[0]:
            if b'cgo_ldflag' in Path(file).read_bytes():
                raise ValueError('cgo package outside the standard library')
    return {**c_tools(env), **{name: env.get(name) for name in ENVIRONMENT}}
