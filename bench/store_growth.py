#!/usr/bin/env python3
"""Land repeatedly in one disposable center. Count live bytes from the latest root."""
import argparse
import csv
from pathlib import Path
import struct
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from bench import store


def measure(path):
    image = path.read_bytes()
    magic, end, durable = struct.unpack_from('=8sQQ', image)
    assert magic == b'AIGITDB2' and 48 <= end <= len(image) - 4096
    generation, = struct.unpack_from('=Q', image, 64)
    data = memoryview(image)[4096:4096 + end]
    root, last = struct.unpack_from('<QQ', data, end - 32)
    assert durable <= last
    records = pages = keys = 0
    pending = [root] if root else []
    while pending:
        page = pending.pop()
        level, count = data[page:page + 2]
        assert 1 <= count <= 32
        stride = 16 if level else 8
        pages += 2 + count * stride
        for at in range(page + 2, page + 2 + count * stride, stride):
            if level:
                child, = struct.unpack_from('<Q', data, at + 8)
                assert child < page
                pending.append(child)
            else:
                pos, = struct.unpack_from('<Q', data, at)
                key, value = struct.unpack_from('<QQ', data, pos)
                assert pos + 16 + key + value <= page
                records += 16 + key + value
                keys += 1
    return dict(size=len(image), end=end, last=last, durable=durable, generation=generation,
                keys=keys, records=records, pages=pages, ratio=len(image) / (records + pages))


def check_space(turn, generation, ratio):
    # The first allocation dominates a tiny center. Check this workload
    # after its first replacement, then again beyond the warm-up.
    if generation:
        assert ratio <= 3, (turn, ratio)
    if turn >= 64:
        assert generation and ratio <= 2, (turn, generation, ratio)


def run(root, exe, rounds):
    ws, env = store.new_center(root, 'growth', exe, 1, False)
    path = ws.repo / '.git/aigit/state.db'
    previous = measure(path)
    writer = csv.DictWriter(sys.stdout, ['turn', 'ms', *previous])
    writer.writeheader()
    replies = []
    for turn in range(1, rounds + 1):
        store.b.write_wd(ws, 0, f'land {turn}\n')
        result, ms = store.b.must_json(exe, ws.workdirs[0], env, 'land')
        assert result['entry']['state'] == 'landed' and 'work_error' not in result
        replies.append(result)
        sample = measure(path)
        assert sample['last'] > previous['last'] and sample['durable'] == sample['last']
        assert sample['generation'] >= previous['generation']
        writer.writerow(dict(turn=turn, ms=ms, **sample))
        sys.stdout.flush()
        check_space(turn, sample['generation'], sample['ratio'])
        previous = sample
    store.b.settle_queue_run(exe, ws.repo, env)
    line = store.b.qb.must_run(['git', 'rev-list', '--first-parent', 'refs/aigit/main'], ws.repo, env).splitlines()
    assert len(line) == rounds + 1
    final = store.b.qb.must_run(['git', 'show', 'refs/aigit/main:w00.txt'], ws.repo, env)
    assert final.strip() == ws.expected[0].strip()
    entries = store.request(ws, exe, env, 'queue', all=True)['entries']
    changes = store.request(ws, exe, env, 'changes', all=True, **{'with': ['landings']})['changes']
    events = store.request(ws, exe, env, 'events', since=0, on_disk=True, limit=previous['last'])['events']
    assert [e['seq'] for e in events] == list(range(1, previous['last'] + 1))
    store.verify_landings(entries, changes, replies, events, line)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('rounds', type=int)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='aigit-growth-') as tmp:
        run(Path(tmp), args.exe.resolve(), args.rounds)
