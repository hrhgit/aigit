"""Replay file contents from a first-parent history, without changing the repository.

Requires Python 3.14 with compression.zstd and Git. Example:
python3 measure.py . HEAD '*.rs'
"""

import argparse
from collections import Counter, defaultdict
from compression import zstd
from hashlib import sha256
from pathlib import Path
import subprocess
import tempfile


BLOCK = 64 * 1024
GEAR = [int.from_bytes(sha256(bytes([i])).digest()[:8]) for i in range(256)]


def history(repo, revision, pattern):
    rows = subprocess.check_output([
        'git', '-C', repo, 'log', '--first-parent', '--reverse', '--root',
        '--no-renames', '--raw', '--no-abbrev', '-z', '--format=', revision, '--', pattern,
    ]).split(b'\0')
    paths = defaultdict(list)
    for meta, name in zip(rows[::2], rows[1::2]):
        _, mode, _, after, _ = meta.split()
        if mode in (b'100644', b'100755'):
            paths[name].append(after)
    return {name: ids for name, ids in paths.items() if len(ids) > 1}


def blobs(repo, ids):
    with tempfile.TemporaryFile() as queries:
        queries.writelines(oid + b'\n' for oid in ids)
        queries.seek(0)
        with subprocess.Popen(['git', '-C', repo, 'cat-file', '--batch'],
                              stdin=queries, stdout=subprocess.PIPE) as git:
            for oid in ids:
                found, kind, length = git.stdout.readline().split()
                assert found == oid and kind == b'blob'
                data = git.stdout.read(int(length))
                assert git.stdout.read(1) == b'\n'
                yield data
        if git.returncode:
            raise RuntimeError('git cat-file failed')


def packed(repo, objects):
    if any(b'\n' in name for name in objects.values()):
        raise ValueError('git pack-objects needs one entry per line')
    entries = b''.join(oid + b' ' + name + b'\n' for oid, name in objects.items())
    with tempfile.TemporaryFile() as out:
        subprocess.run(['git', '-C', repo, 'pack-objects', '--stdout', '--threads=1',
                        '--delta-base-offset', '--no-reuse-object', '-q'],
                       input=entries, stdout=out, check=True)
        return out.tell()


def fixed_chunks(data):
    for start in range(0, len(data), BLOCK):
        yield data[start:start + BLOCK]


def variable_chunks(data):
    """Illustrative rolling boundary, 16 to 256 KiB, not tuned for throughput."""
    start = 0
    while start < len(data):
        stop = min(len(data), start + BLOCK * 4)
        rolling = 0
        for offset in range(start + BLOCK // 4, stop):
            rolling = ((rolling << 1) + GEAR[data[offset]]) & (BLOCK - 1)
            if rolling == 0:
                stop = offset + 1
                break
        yield data[start:stop]
        start = stop


def encode(data):
    compressed = zstd.compress(data, level=3)
    if len(compressed) < len(data):
        return b'z' + compressed
    return b'r' + data


def decode(record):
    if record[:1] == b'z':
        return zstd.decompress(record[1:])
    assert record[:1] == b'r'
    return record[1:]


def split_cost(parts, records, original):
    added = 1
    restored = bytearray()
    for part in parts:
        key = sha256(part).digest()
        added += len(key)
        if key not in records:
            record = encode(part)
            added += len(key) + len(record)
            records[key] = record
        restored.extend(decode(records[key]))
    assert restored == original
    return added


def delta_record(base, data):
    dictionary = zstd.ZstdDict(base, is_raw=True).as_prefix
    settings = {zstd.CompressionParameter.compression_level: 3}
    if len(base) > 2 ** 20:
        settings[zstd.CompressionParameter.enable_long_distance_matching] = 1
        settings[zstd.CompressionParameter.window_log] = 25
    return sha256(base).digest() + zstd.compress(data, options=settings, zstd_dict=dictionary)


def restore_delta(base_record, diff):
    base = decode(base_record)
    assert sha256(base).digest() == diff[:32]
    dictionary = zstd.ZstdDict(base, is_raw=True).as_prefix
    return zstd.decompress(diff[32:], zstd_dict=dictionary)


class Group:
    """Compare compressing adjacent versions of one file as a unit."""

    def __init__(self, target):
        self.target = target
        self.records = []
        self.length = 0
        self.stored = 0
        self.decoded = 0

    def add(self, data):
        if self.length + len(data) > self.target:
            self.flush()
        self.records.append(data)
        self.length += len(data)

    def flush(self):
        if not self.records:
            return
        packed = encode(b''.join(self.records))
        # Charge one length per version. A random read decodes the entire group.
        self.stored += len(packed) + 4 * len(self.records)
        self.decoded += self.length * len(self.records)
        block = decode(packed)
        offset = 0
        for data in self.records:
            end = offset + len(data)
            assert block[offset:end] == data
            offset = end
        self.length = 0
        self.records.clear()


def measure(paths, stream):
    seen, fixed, variable = set(), {}, {}
    total, later = Counter(), Counter()
    groups = [Group(size * 1024) for size in (64, 256, 1024, 4096)]
    for ids in paths.values():
        base = b''
        base_record = None
        for i, oid in enumerate(ids):
            data = next(stream)
            if oid in seen:
                continue
            seen.add(oid)
            for group in groups:
                group.add(data)
            full = encode(data)
            assert decode(full) == data
            costs = Counter(raw=len(data), full=len(full))
            costs['fixed'] = split_cost(fixed_chunks(data), fixed, data)
            costs['variable'] = split_cost(variable_chunks(data), variable, data)
            diff = delta_record(base, data) if len(base) >= 8 else None
            if diff is not None and 1 + len(diff) < len(full):
                costs['anchor'] = 1 + len(diff)
                costs['deltas'] = 1
                assert restore_delta(base_record, diff) == data
            else:
                costs['anchor'] = len(full)
                base, base_record = data, full
            total.update(costs)
            if i:
                later.update(costs)
        for group in groups:
            group.flush()
    assert next(stream, None) is None
    return total, later, groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('repo', type=Path)
    parser.add_argument('revision')
    parser.add_argument('pattern')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run without -O to verify restored contents')
    revision = subprocess.check_output([
        'git', '-C', args.repo, 'rev-parse', '--verify', '--end-of-options',
        args.revision + '^{commit}',
    ]).strip().decode('ascii')
    paths = history(args.repo, revision, args.pattern)
    if not paths:
        raise ValueError('no repeated paths in this history')
    ids = [oid for group in paths.values() for oid in group]
    objects = {oid: name for name, group in paths.items() for oid in group}
    print(args.pattern, 'paths', len(paths), 'versions', len(ids), 'unique', len(objects), flush=True)
    total, later, groups = measure(paths, blobs(args.repo, ids))
    total['git_pack'] = packed(args.repo, objects)
    print('total bytes', dict(total))
    print('after first per path', dict(later))
    for group in groups:
        ratio = group.decoded / total['raw'] if total['raw'] else 0
        print('group KiB', group.target // 1024, 'bytes', group.stored,
              'decoded / requested', round(ratio, 2))


if __name__ == '__main__':
    main()
