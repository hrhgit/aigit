"""Compare failure-driven splitting with exact search on recorded Go outcomes."""

from collections import Counter, defaultdict
import fileinput
from functools import cache
from itertools import permutations
import json

from posterior import emit


def split_after_failure(weights, check):
    """Check all available edits first. Divide failed groups and retest each
    addition with the edits already kept. The empty baseline must pass."""
    test = cache(check)

    def attempt(kept, pending):
        if not pending:
            return kept
        candidate = kept | sum(pending)
        if test(candidate):
            return candidate
        if len(pending) == 1:
            return kept
        middle = len(pending) // 2
        first = attempt(kept, pending[:middle])
        return attempt(first, pending[middle:])

    return attempt(0, sorted(weights, key=lambda bit: (-weights[bit], bit)))


def replay(rows, totals):
    # Use unchanged tests. Tests added with a feature can fail on the baseline.
    passed = {m for m, row in rows.items() if row.get('before', {}).get('ok')}
    assert 0 in passed and rows.keys() == set(range(len(rows)))
    for available in sorted(rows):
        options = sorted((m for m in rows if m and m & available == m),
                         key=lambda m: (-m.bit_count(), m))
        optimum = max((m.bit_count() for m in options if m in passed), default=0)
        bits = {1 << i: 1 for i in range(available.bit_length()) if available & (1 << i)}
        for policy in ('ordered', 'split', 'complete'):
            trace = {}

            def check(mask):
                assert mask in options and mask not in trace
                trace[mask] = mask in passed
                return trace[mask]

            if policy == 'ordered':
                answer = next((m for m in options if check(m)), 0)
            else:
                answer = split_after_failure(bits, check)
                if policy == 'complete':
                    # Only revisit untested alternatives that can improve the answer.
                    remaining = (m for m in options if m not in trace
                                 and m.bit_count() > answer.bit_count())
                    answer = next((m for m in remaining if check(m)), answer)
            assert answer in passed and answer & available == answer
            assert policy == 'split' or answer.bit_count() == optimum
            for limit in range(16):
                tried = list(trace)[:limit]
                best = max((m.bit_count() for m in tried if trace[m]), default=0)
                remaining = max((m.bit_count() for m in options if m not in tried), default=0)
                cost = sum(rows[m]['compile_ms'][1] + rows[m].get('before_ms', [0, 0])[1]
                           for m in tried)
                totals[policy, limit].update(scenarios=1, calls=len(tried), cpu_ms=cost,
                                             retained=best, possible=optimum, exact=int(best == optimum),
                                             certified=int(remaining <= best))


def sensitivity(rows):
    # Change only the tie order. Reuse the same measured result for every
    # identical tree and compare the end result with the exhaustive optimum.
    histogram = Counter()
    for order in permutations(range((len(rows) - 1).bit_length())):
        def rename(mask):
            return sum(1 << j for j, i in enumerate(order) if mask & (1 << i))

        totals = defaultdict(Counter)
        replay({rename(m): row for m, row in rows.items()}, totals)
        final = totals['split', 15]
        histogram[final['possible'] - final['retained']] += 1
    return histogram


if __name__ == '__main__':
    groups = defaultdict(dict)
    for line in fileinput.input():
        entry = json.loads(line)
        if 'mask' in entry:
            assert entry['mask'] not in groups[entry['commit']]
            groups[entry['commit']][entry['mask']] = entry
    assert sorted(map(len, groups.values())) == [4, 16, 16]
    combined = defaultdict(Counter)
    for commit, rows in groups.items():
        replay(rows, combined)
        emit(commit=commit, extra_stopped_by_order=sensitivity(rows))
    for (policy, limit), row in combined.items():
        emit(policy=policy, limit=limit, **row)
