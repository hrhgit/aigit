"""Summarize one read-only snapshot and optionally export anonymous replay rows."""

import argparse
import csv
import math
import sqlite3
from collections import Counter
from contextlib import closing
from datetime import datetime
from pathlib import Path
from statistics import median


DATABASE = Path.home() / '.local/state/aigit/test/jobs-history.db'


def stamp(ms):
    return datetime.fromtimestamp(ms / 1000).astimezone().isoformat(timespec='seconds')


def distribution(label, values):
    if not values:
        print(label, 'n=0')
        return
    values.sort()
    p95 = values[math.ceil(len(values) * .95) - 1]
    print(label, 'n', len(values), 'total_ms', sum(values), 'zero', values.count(0),
          'min/median/p95/max_ms', values[0], median(values), p95, values[-1])


def overlap(rows):
    # Half-open intervals. Coalesce events with identical timestamps.
    events = Counter()
    for row in rows:
        if row['start'] is not None and row['finish'] > row['start']:
            events[row['start']] += 1
            events[row['finish']] -= 1
    durations = Counter()
    active = 0
    previous = None
    for now, delta in sorted(events.items()):
        if active:
            durations[active] += now - previous
        previous = now
        active += delta
    assert active == 0
    assert sum(n * ms for n, ms in durations.items()) == sum(
        max(0, r['finish'] - r['start']) for r in rows if r['start'] is not None)
    print('concurrency: busy ms', dict(sorted(durations.items())))


def timed_rows(rows):
    return [r for r in rows if r['run'] is not None and r['start'] is not None]


def report(label, rows):
    timed = timed_rows(rows)
    print(label, 'records', len(rows), 'started', sum(r['start'] is not None for r in rows),
          'estimated', sum(r['estimate'] is not None for r in rows),
          'estimated among timed', sum(r['estimate'] is not None for r in timed))
    distribution('wait', [r['wait'] for r in rows if r['wait'] is not None])
    distribution('run', [r['run'] for r in timed])
    overlap(rows)
    seen = Counter()
    repeats = []
    for row in timed:
        key = row['job_key']
        if key:
            if seen[key]:
                repeats.append(row['run'])
            seen[key] += 1
    print('keyed', sum(seen.values()), 'distinct', len(seen),
          'repeated keys', sum(n > 1 for n in seen.values()))
    distribution('repeat run', repeats)


def export(rows, path):
    rows = sorted(timed_rows(rows), key=lambda r: r['submitted'])
    if not rows:
        raise ValueError('no timed records')
    origin = rows[0]['submitted']
    seen = set()

    def seconds(ms):
        return (ms + 500) // 1000

    with path.open('w', newline='', encoding='utf-8') as file:
        writer = csv.writer(file, lineterminator='\n')
        writer.writerow(['arrive', 'run', 'wait', 'est', 'compile', 'packages', 'repeat', 'source'])
        for row in rows:
            source = {'exec': 'exec', '_fast': 'fast'}[row['source']]
            key = row['job_key']
            repeat = source == 'exec' and key in seen
            if key and source == 'exec':
                seen.add(key)
            estimate = 0 if row['estimate'] is None else max(1, seconds(row['estimate']))
            # No phase or package data in this database. Disable both replay transforms.
            writer.writerow([seconds(row['submitted'] - origin), max(1, seconds(row['run'])),
                             seconds(row['wait']), estimate, 0, 1, int(repeat), source])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=datetime.fromisoformat, help='exclusive finish time (ISO 8601)')
    parser.add_argument('--csv', type=Path, help='anonymous trace for test_design_check.py')
    args = parser.parse_args()
    cutoff = int(args.before.timestamp() * 1000) if args.before else None
    with closing(sqlite3.connect(DATABASE.as_uri() + '?mode=ro', uri=True)) as db:
        db.row_factory = sqlite3.Row
        rows = db.execute('''
            SELECT json_extract(sample, '$.source') AS source,
                   json_extract(sample, '$.test_key') AS job_key,
                   json_extract(sample, '$.submitted_at_ms') AS submitted,
                   json_extract(sample, '$.started_at_ms') AS start,
                   json_extract(sample, '$.finished_at_ms') AS finish,
                   json_extract(sample, '$.estimated_ms') AS estimate,
                   json_extract(sample, '$.wait_ms') AS wait,
                   json_extract(sample, '$.run_ms') AS run
            FROM samples WHERE ?1 IS NULL OR finish < ?1 ORDER BY start, id
        ''', (cutoff,)).fetchall()
    if rows:
        print(stamp(min(r['submitted'] for r in rows)), stamp(max(r['finish'] for r in rows)))
    report('all', rows)
    report('exec', [r for r in rows if r['source'] == 'exec'])
    if args.csv:
        export(rows, args.csv)
