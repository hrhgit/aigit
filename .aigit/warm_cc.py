"""Reuse C objects where the compiler has no cache of its own.

Only called by warm-cc for the reviewed releases in warm-native. The identity
is the fully preprocessed source, so headers, macros and the compilation
directory all take part without having to be listed.
"""

import sys

if sys.version_info < (3, 11):
    import os
    os.execvp('cc', ['cc', *sys.argv[1:]])

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

from warm import CACHE_ERRORS, cache_root, key, publish, restore, trace, turn
from warm_tools import native


def preprocessed(compiler, args, place):
    # Everything but the destination stays as the caller wrote it.
    command = [*args[:place - 1], *args[place + 1:]]
    command[command.index('-c')] = '-E'
    # Warnings belong to the compilation itself, which repeats them.
    with subprocess.Popen([compiler, *command], stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as child:
        checksum = hashlib.file_digest(child.stdout, 'sha256').hexdigest()
    if child.returncode:
        raise ValueError('cannot preprocess')
    return checksum


def compile_object(args):
    compiler = shutil.which('cc')
    result = None
    try:
        place = args.index('-o') + 1
        output = Path(args[place])
        folder = os.fsencode(output.parent)
        # The object must not depend on the build directory. Flags may name it.
        named = [arg.replace(str(output.parent), 'OUT_DIR') for arg in args]
        identity = key([native.c_tools(os.environ), os.getcwd(), named,
                        {name: os.getenv(name) for name in native.ENVIRONMENT},
                        preprocessed(compiler, args, place)])
        directory = cache_root('cc') / identity
        with turn(directory):
            if directory.is_dir():
                try:
                    record = json.loads((directory / 'record.json').read_bytes())
                    restore(directory, record, {'object': output}, lock='self')
                    sys.stderr.write(record['stderr'])
                    trace(f'C hit {output.name}')
                    result = 0
                    return result
                except CACHE_ERRORS as error:
                    trace(f'C restore: {error}')
            child = subprocess.run([compiler, *args], stderr=subprocess.PIPE)
            result = child.returncode
            sys.stderr.buffer.write(child.stderr)
            if result == 0 and folder not in output.read_bytes() and folder not in child.stderr:
                publish(directory, {'object': output}, {'stderr': child.stderr.decode()}, lock='self')
                trace(f'C saved {output.name}')
    except CACHE_ERRORS as error:
        trace(f'C bypass: {error}')
    if result is None:
        os.execv(compiler, [compiler, *args])
    return result if result >= 0 else 128 - result


if __name__ == '__main__':
    sys.exit(compile_object(sys.argv[1:]))
