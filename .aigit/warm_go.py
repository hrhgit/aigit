"""Go test fixtures: let the Go driver decide when to compile and link."""

import sys

if __name__ == '__main__' and sys.version_info < (3, 11):
    import os
    os.execvp(sys.argv[1], sys.argv[1:])

from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import subprocess
import time

from warm_tools import native
from warm import CACHE_ERRORS, cache_root, check_times, digest, key, publish, restore, trace, turn


def go_first_build(args):
    # Only serialize while the standard library cache is empty. Each driver
    # still examines its own checkout and decides which stages it needs.
    cache = Path(os.environ['AIGIT_WARM_GO_CACHE'])
    result = None
    try:
        with turn(cache_root('go-start') / key(str(cache))):
            if not (cache / 'trim.txt').is_file():
                # Build the initial packages inside Go. The cold-cache owner
                # already has exclusive access, so launching a wrapper for
                # each standard library tool would only add startup costs.
                hook = args.index('-toolexec')
                listing = ['go', 'list', '-export', *args[2:hook], *args[hook + 2:args.index('-o')],
                           args[-1]]
                status = subprocess.call(listing, stdout=subprocess.DEVNULL)
                result = status if status else subprocess.call(args)
    except CACHE_ERRORS as error:
        trace(f'Go start: {error}')
    if result is not None:
        return result
    os.execvp(args[0], args)


def go_action(args):
    # Go has chosen its inputs and assigned a provisional ID. The final
    # component is a placeholder that Go rewrites in each private copy.
    if Path(args[0]).name == 'compile':
        # Pure Go, with one archive output. Keep assembly, embed and other
        # generated inputs under the Go driver's control.
        if not {'-complete', '-pack', '-trimpath', '-buildid'}.issubset(args):
            return None
        if {'-asmhdr', '-embedcfg', '-linkobj', '-symabis'}.intersection(args):
            return None
        identifier = args[args.index('-buildid') + 1]
        parts = identifier.split('/')
        sources = args[args.index('-pack') + 1:]
        if not sources or not all(s.endswith('.go') for s in sources):
            return None
        if len(parts) == 2 and parts[0] and parts[0] == parts[1]:
            return 'go-compile', 'archive', identifier, list(map(Path, sources)), {}
    else:
        ids = [arg for arg in args if arg.startswith('-buildid=')]
        if len(ids) != 1:
            return None
        parts = ids[0].removeprefix('-buildid=').split('/')
        if len(parts) == 4 and all(parts) and parts[0] == parts[3] and '-importcfg' in args:
            config = Path(args[args.index('-importcfg') + 1]).read_text()
            if 'packageshlib ' in config:
                return None
            # Go's linkActionID does not identify C tools and libraries. Keep
            # them beside the program, which the small client then ignores.
            record = None
            if 'packagefile runtime/cgo=' in config:
                record = {'tools': native.go_link(config, os.environ)}
            return 'go-link', 'program', ids[0], [], record
    return None


@contextmanager
def package_turn(directory):
    # The Go driver keeps its own finished archive. A raw copy only serves
    # overlapping misses. Join before waiting so the first finisher cannot
    # remove the file while another process still needs it.
    directory.parent.mkdir(parents=True, exist_ok=True)
    with directory.with_suffix('.users').open('ab') as users:
        fcntl.flock(users, fcntl.LOCK_SH)
        try:
            with turn(directory):
                yield
        finally:
            fcntl.flock(users, fcntl.LOCK_UN)
            try:
                fcntl.flock(users, fcntl.LOCK_EX | fcntl.LOCK_NB)
                if directory.exists():
                    (directory / 'archive').unlink(missing_ok=True)
                    (directory / 'record.json').unlink(missing_ok=True)
                    directory.rmdir()
            except BlockingIOError:
                pass  # Another current or arriving user will clean up.
            except OSError as error:
                trace(f'Go cleanup: {error}')


def go_tool(args):
    inherited = os.environ.pop('AIGIT_WARM_GO_TURN', None)
    try:
        if inherited is not None:
            inherited = int(inherited)
            os.set_inheritable(inherited, False)
        action = go_action(args)
    except CACHE_ERRORS as error:
        trace(f'Go inputs: {error}')
        action = None
    if not action:
        os.execvp(args[0], args)
    namespace, label, identifier, sources, details = action
    files = {label: Path(args[2])}
    result = None
    try:
        started = time.time_ns()
        # Unlike the selected link archives, source files can be edited while
        # the compiler waits. Match the actual bytes and check for later edits.
        identity = [identifier, [digest(p) for p in sources]] if sources else identifier
        directory = cache_root(namespace) / key(identity)
        with package_turn(directory) if sources else turn(directory, inherited=inherited):
            check_times(sources, started)
            if directory.is_dir():
                try:
                    if details is not None:
                        record = json.loads((directory / 'record.json').read_bytes())
                        if record.get('tools') != details.get('tools'):
                            raise ValueError('different C tools')
                    else:
                        record = {'digest': (directory / 'checksum').read_text().strip()}
                    restore(directory, record, files, lock=None if sources else 'self')
                    trace(f'Go hit {label} {identifier}')
                    result = 0
                    return result
                except CACHE_ERRORS as error:
                    trace(f'Go restore: {error}')
            start = time.monotonic_ns()
            result = subprocess.call(args)
            cost = time.monotonic_ns() - start
            if result == 0:
                try:
                    check_times(sources, started)
                    package = os.getenv('TOOLEXEC_IMPORTPATH')
                    hint = directory.parent / 'last' / key(package) if package and not sources else None
                    publish(directory, files, details, hint,
                            lock=None if sources else 'self', cost_ns=cost)
                    trace(f'Go saved {label} {identifier}')
                except CACHE_ERRORS as error:
                    trace(f'Go save: {error}')
            return result
    except CACHE_ERRORS as error:
        trace(f'Go bypass: {error}')
        if result is not None:
            return result
        os.execvp(args[0], args)


if __name__ == '__main__':
    entry = go_first_build if sys.argv[1] == 'go' else go_tool
    sys.exit(entry(sys.argv[1:]))
