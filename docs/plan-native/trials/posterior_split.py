"""Can ordinary diff hunks recover the two features without hand-pairing edits?"""

from collections import Counter, defaultdict
import json
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from minimum_impact import LANDING, compile_packet, decode, go_hit, historical, receivers
from posterior import emit, git, measure


def split():
    path = 'warm_client.rs'
    old, new = [historical(path, version).splitlines(keepends=True) for version in (False, True)]
    patch = git('diff', '--no-color', '--no-ext-diff', '-U0', LANDING + '^', LANDING,
                '--', '.aigit/' + path)
    hunks = []
    groups = defaultdict(int)
    # This fixture has simple top-level Rust functions. Include the leading
    # comment of a new function in the hunk that introduces it.
    for match in re.finditer(rb'^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@', patch, re.M):
        a, deleted, b, added = map(int, match.groups(b'1'))
        a -= deleted > 0
        b -= added > 0
        end = b + added
        header = next((line for line in reversed(new[:end]) if line.startswith(b'fn ')), None)
        key = header.split(b'(')[0].decode() if header else 'imports'
        groups[key] |= 1 << len(hunks)
        hunks.append((a, a + deleted, new[b:end]))

    def render(mask):
        lines = old.copy()
        for i in reversed(range(len(hunks))):
            if mask & (1 << i):
                start, end, replacement = hunks[i]
                lines[start:end] = replacement
        return b''.join(lines)

    count = 1 << len(hunks)
    assert render(0) == b''.join(old) and render(count - 1) == b''.join(new)
    return render, count, groups


def observe(root, source, readers, program):
    client = root / 'client'
    build = subprocess.run(['rustc', '--edition=2021', '--error-format=json', '-', '-o', client],
                           cwd=root, input=source, capture_output=True)
    if build.returncode:
        errors = [json.loads(line) for line in build.stderr.splitlines()]
        if not any(e['level'] == 'error' and e['code'] for e in errors):
            raise RuntimeError(build.stderr)
        return None
    hits = go_hit(root, client, program)
    assert hits in (0, 1)
    probe = root / 'probe.rs'
    probe.write_text('fn main() { let unused = 1; println!("rust-ok"); }\n')
    loud = compile_packet(root, source)
    # Short messages matter too. Reuse the compiled sender for a completely
    # silent rustc run, where replacing the first eight bytes can panic.
    probe.write_text('fn main() { println!("rust-ok"); }\n')
    quiet = subprocess.run([root / 'capture', '--nocapture'], cwd=root, capture_output=True)
    if quiet.returncode:
        return 'silent_failure'
    assert not quiet.stderr and subprocess.check_output([root / 'probe']) == b'rust-ok\n'
    samples = [loud, ((root / 'packet').read_bytes(), quiet.stderr)]
    results = {}
    # Flip the Python decoder and the save signature independently. The
    # original replay required these to be selected as a unit.
    for pair in range(4):
        target = SimpleNamespace(Batch=readers[pair & 1].Batch, Build=readers[pair >> 1].Build)
        try:
            args = [decode(target, data) for data, _ in samples]
        except TypeError:
            continue
        if all(saved and saved[0] == msg for saved, (_, msg) in zip(args, samples, strict=True)):
            timed = all(len(saved) == 2 and saved[1] > 0 for saved in args)
            results[pair] = hits + int(timed)
    return results


def evaluate(root, render, count, groups, grouped):
    clients = [m for m in range(count) if not grouped or together(m, groups.values())]
    readers = receivers(root)
    (root / 'probe.go').write_text('package main\nimport "fmt"\nfunc main(){fmt.Println("go-ok")}\n')
    subprocess.run(['go', 'build', '-o', 'original', 'probe.go'], cwd=root, check=True)
    program = (root / 'original').read_bytes()
    valid = {}
    metrics = Counter(clients=len(clients), candidates=4 * len(clients))
    for client in clients:
        results = observe(root, render(client), readers, program)
        if results is None:
            continue
        metrics['compiled'] += 1
        if results == 'silent_failure':
            metrics['silent_failure'] += 1
            continue
        for pair, kept in results.items():
            valid[client + count * pair] = kept
    assert valid[0] == 0 and valid[4 * count - 1] == 2
    return valid, dict(metrics)


def together(mask, groups):
    return all(mask & group in (0, group) for group in groups)


def scores(valid, count, groups):
    # All combinations of unavailable edits, including none and all. A new
    # build is not required per conflict: identical source inputs share work.
    plans = range(count * 4)
    rules = dict(whole=[count * 4 - 1], file=[count - 1], function=groups.values(), hunk=[])
    report = {}
    for name, binding in rules.items():
        options = [m for m in valid if together(m, binding)]
        best = [max(valid[m] for m in options if not m & blocked) for blocked in plans]
        # Blind selection by amount of code retained is an additional policy
        # to compare with actually observing the two optional capabilities.
        ordered = sorted(options, key=lambda m: (-m.bit_count(), m))
        blind = [valid[next(m for m in ordered if not m & blocked)] for blocked in plans]
        report[name] = dict(usable=len(options), kept=sum(best), loss=2 * len(plans) - sum(best),
                            blind_kept=sum(blind), blind_suboptimal=sum(a < b for a, b in zip(blind, best)))
    return report


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    render, count, groups = split()
    emit(rust_groups=groups, rust_variants=count, optional_inputs=2)
    previous = None
    for grouped in (True, False):
        times = {}
        with measure(times, 'wall_cpu_ms'), TemporaryDirectory() as folder:
            valid, metrics = evaluate(Path(folder).resolve(), render, count, groups, grouped)
        emit(grouped=grouped, metrics=metrics, valid=valid, **times)
        if previous is not None:
            assert previous == {m: v for m, v in valid.items() if together(m, groups.values())}
            emit(conflicts=4 * count, scores=scores(valid, count, groups))
        previous = valid
