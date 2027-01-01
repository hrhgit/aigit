"""Count requests on the two worker streams in a separate, untimed run."""
from collections import Counter
from contextlib import ExitStack
import json
from pathlib import Path
import shlex
import shutil
import tempfile
from time import sleep

from multi_daemon import Center, check, setup


def counts(root):
    result = Counter()
    for path in root.glob('*.requests'):
        for line in path.read_bytes().splitlines(keepends=True):
            if line.endswith(b'\n'):
                request = json.loads(line)
                kind = request['op']
                if request.get('on_disk'):
                    kind += '-disk'
                result[kind] += 1
    return result


def measure(root):
    source, base = setup(root)
    binary = Path(shutil.which('aigit')).resolve(strict=True)
    machines = [Center(root, source, name) for name in ('east', 'west')]
    with ExitStack() as cleanup:
        for m in machines:
            check(json.loads(m.call('aigit-multi', 'run', '--once', '--json'))['ok'], True)
        for m in machines:
            log = root / (m.name + '.requests')
            proxy = root / (m.name + '.sh')
            proxy.write_text(f'''#!/bin/sh
if [ "$1" = request ] && [ "$2" = --stream ]; then
    tee -a {shlex.quote(str(log))} | {shlex.quote(str(binary))} "$@"
else
    exec {shlex.quote(str(binary))} "$@"
fi
''')
            proxy.chmod(0o755)
            m.env['AIGIT_EXE'] = str(proxy)
            m.start()
            cleanup.callback(m.stop)
        for m in machines:
            m.settle()
        sleep(3)
        start = counts(root)
        sleep(10)
        idle = counts(root)
        if not idle - start:
            raise RuntimeError('no stream requests captured')
        updates = [m.publish(0) for m in machines]
        for m, target in zip(reversed(machines), updates):
            while m.visible(target) is None:
                check(m.child.poll(), None)
                sleep(.02)
        for m in machines:
            m.settle()
            check(m.call('git', 'rev-parse', 'refs/aigit/main'), base)
        print(json.dumps(dict(binary=str(binary), idle=idle-start, active=counts(root)-idle)))


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='multi-streams-') as tmp:
        measure(Path(tmp))
