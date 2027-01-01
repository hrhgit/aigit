"""Replay chronological choices. Run in the pinned repository from route_collect.

Prices are microseconds, summed over the crossed warm pairs and divided by two.
The predictor sees only hints and completed earlier batches. A lookup of the
current truth table represents performing exactly one selected operation.
"""

import argparse
from collections import Counter, defaultdict
import csv
from dataclasses import dataclass
from decimal import Decimal
from itertools import combinations
from pathlib import Path

from posterior import emit
from route_collect import KIT, batches, packages
from route_holdout import cases as holdout_cases

DATA = Path(__file__).with_name('testdata')
POLICIES = ('screen', 'direct', 'after_failure', 'first_screen', 'prior', 'coedit',
            'names', 'static', 'dynamic', 'static_order', 'reorder', 'lazy', 'online', 'perfect')
REORDER = {'static_order', 'reorder', 'lazy', 'online'}
SYMBOLS = {'names', 'static', 'dynamic'} | REORDER


@dataclass(frozen=True)
class Hint:
    names: bool
    members: bool
    split: bool
    setup: int
    query: int

    @property
    def risk(self):
        return self.names or self.members


@dataclass(frozen=True)
class Observation:
    direct: int
    screened: int
    ok: bool
    built: bool

    @property
    def saving(self):
        return self.direct - self.screened


def read_csv(path):
    data = {}
    with path.open() as stream:
        for row in csv.DictReader(stream):
            key = row['commit'], int(row['mask'])
            if key in data:
                raise ValueError(('duplicate', key))
            data[key] = row
    return data


def us(value):
    return int(Decimal(value) * 1000)


def observation(row, phases, unit):
    def price(action):
        values = [us(row[f'{phase}_{action}_{unit}']) for phase in phases]
        return sum(values) // len(values)

    built, passed = int(row['build']), int(row['direct'])
    assert built in (0, 1) and passed in (0, 1) and passed <= built
    assert not passed or int(row['tests']) > 0
    assert all(bool(row[f'{p}_after_{unit}']) == built for p in phases)
    return Observation(price('direct'), price('build') + (price('after') if built else 0),
                       bool(passed), bool(built))


def code_flags(row):
    return bool(int(row['missing']) or int(row['duplicates'])), bool(int(row['fields']))


def features(row, unit):
    return Hint(*code_flags(row),
                bool(int(row['split'])), us(row['setup_' + unit]), us(row['query_' + unit]))


class History:
    """Compare total observed prices within past strata. One observation per mask."""
    def __init__(self):
        self.savings = Counter()
        self.count = Counter()
        self.passes = Counter()

    def learn(self, hints, observations):
        for mask, row in observations.items():
            hint = hints[mask]
            for key in (('all',), ('split', hint.split), ('names', hint.names), ('risk', hint.risk)):
                self.savings[key] += row.saving
                self.count[key] += 1
                self.passes[key] += int(row.ok)

    def choose(self, policy, hint, step):
        if policy == 'screen':
            return True
        if policy == 'direct':
            return False
        if policy == 'after_failure':
            return step > 0
        if policy == 'first_screen':
            return step == 0
        if policy in ('static', 'static_order'):
            return hint.risk
        if policy == 'prior':
            return self.savings['all',] > 0
        if policy == 'coedit':
            return self.savings['split', hint.split] > 0
        if policy == 'names':
            return self.savings['names', hint.names] > 0
        if policy == 'lazy' and not step:
            return False
        if policy in ('dynamic', 'reorder', 'lazy'):
            return self.savings['risk', hint.risk] > 0
        raise ValueError(policy)

    def priority(self, hint):
        key = 'risk', hint.risk
        if not self.count[key]:
            return 0
        return -self.passes[key] / self.count[key]


class SelectedHistory:
    """Observe only the price and verdict of the action actually taken.

    Hold the policy fixed for a whole commit. After the first two exposures
    per stratum this is greedy, so the estimates may stay biased.
    """
    def __init__(self):
        self.cost = Counter()
        self.count = Counter()
        self.passes = Counter()
        self.pending = {}

    def choose(self, policy, hint, step):
        direct = hint.risk, False
        screen = hint.risk, True
        if not self.count[direct]:
            return False
        if not self.count[screen]:
            return True
        return self.cost[screen] * self.count[direct] < self.cost[direct] * self.count[screen]

    def priority(self, hint):
        count = self.count[hint.risk, True] + self.count[hint.risk, False]
        return -self.passes[hint.risk] / count if count else 0

    def finish_batch(self):
        for risk, screen, cost, ok in self.pending.values():
            self.count[risk, screen] += 1
            self.cost[risk, screen] += cost
            self.passes[risk] += int(ok)
        self.pending.clear()


def options(available):
    mask = available
    while True:
        yield mask
        if mask == 0:
            return
        mask = (mask - 1) & available


def cases(n, scope):
    full = (1 << n) - 1
    if scope == 'all':
        return range(1, full)
    if scope == 'single':
        return [full ^ (1 << i) for i in range(n)]
    if scope == 'double':
        return [full ^ (1 << i) ^ (1 << j) for i, j in combinations(range(n), 2)]
    raise ValueError(scope)


def reference(available, observations):
    # Independent exhaustive audit, including the possibility that no subset works.
    feasible = [m for m, row in observations.items() if row.ok and not m & ~available]
    return max((m.bit_count() for m in feasible), default=-1)


def minimum(available, best, observations):
    # Only for separate cases with fixed independent prices.
    required, ties = [], []
    for m, row in observations.items():
        if m & ~available:
            continue
        price = min(row.direct, row.screened)
        if m.bit_count() > best:
            required.append(price)
        elif row.ok and m.bit_count() == best:
            ties.append(price)
    if best >= 0:
        required.append(min(ties))
    return len(required), sum(required)


def search(available, policy, history, hints, observations, shared, inspected):
    counts = Counter()
    step = 0

    def inspect(m):
        if m not in inspected:
            if not inspected:
                counts['analysis'] += hints[0].setup
            counts['analysis'] += hints[m].query
            inspected.add(m)

    levels = defaultdict(list)
    for mask in options(available):
        levels[mask.bit_count()].append(mask)
    for size in sorted(levels, reverse=True):
        candidates = sorted(levels[size])
        if policy in REORDER and len(candidates) > 1:
            for m in candidates:
                inspect(m)
            if policy == 'static_order':
                candidates.sort(key=lambda m: hints[m].risk)
            else:
                candidates.sort(key=lambda m: history.priority(hints[m]))
        for m in candidates:
            if m not in shared:
                if policy in SYMBOLS and (policy != 'lazy' or step):
                    inspect(m)
                if policy == 'perfect':
                    screen = observations[m].saving > 0  # retrospective comparator only
                else:
                    screen = history.choose(policy, hints[m], step)
                row = observations[m]
                price = row.screened if screen else row.direct
                counts.update(calls=1, screens=int(screen), tests=int(not screen or row.built),
                              checks=price,
                              wrong_cost=max(0, -row.saving if screen else row.saving),
                              possible_direct=max(0, row.saving), possible_screen=max(0, -row.saving))
                shared[m] = row.ok if not screen else (row.built and row.ok)
                if policy == 'online':
                    history.pending[m] = hints[m].risk, screen, price, shared[m]
            if shared[m]:
                return m.bit_count(), counts
            step += 1
    return -1, counts


def replay(data, signals, scope, phases, unit, reuse, detail):
    history = History()
    online = SelectedHistory()
    overall = Counter()
    totals = defaultdict(Counter)
    for commit, paths in batches():
        masks = range(1 << len(paths))
        hints = {m: features(signals[commit, m], unit) for m in masks}
        observations = {m: observation(data[commit, m], phases, unit) for m in masks}
        overall.update(batches=1, trees=len(masks))
        for m, row in observations.items():
            overall.update(failed=int(not row.ok), passed=int(row.ok), build_failed=int(not row.built))
            for label in ('names', 'risk', 'split'):
                if getattr(hints[m], label):
                    overall[label + ('_false_alarm' if row.ok else '_hit')] += 1
        scenarios = list(cases(len(paths), scope))
        targets = {a: reference(a, observations) for a in scenarios}
        impossible = sum(v < 0 for v in targets.values())
        overall.update(scenarios=len(scenarios), impossible=impossible,
                       available=sum(a.bit_count() for a, v in targets.items() if v >= 0),
                       retained=sum(max(0, v) for v in targets.values()),
                       additional_stops=sum(a.bit_count() - v for a, v in targets.items() if v >= 0))
        for a, best in targets.items():
            if not reuse:
                calls, price = minimum(a, best, observations)
                overall.update(minimum_calls=calls, minimum_us=price)
            if best >= 0:
                overall[f'stop_{a.bit_count() - best}'] += 1
        group = {}
        for policy in POLICIES:
            predictor = online if policy == 'online' else history
            shared, inspected = {}, set()
            stats = Counter()
            for available, best in targets.items():
                if not reuse:
                    shared.clear()
                    inspected.clear()
                actual, counts = search(available, policy, predictor, hints, observations, shared, inspected)
                assert actual == best, (commit, policy, available, actual, best)
                if best < 0:
                    stats['infeasible'] += counts['checks'] + counts['analysis']
                    stats['infeasible_calls'] += counts['calls']
                stats.update(counts)
            stats['total'] = stats['checks'] + stats['analysis']
            group[policy] = stats['total']
            totals[policy].update(stats)
        if detail:
            emit(commit=commit[:9], scenarios=len(scenarios), impossible=impossible, costs_us=group)
        # No prices or outcomes from this batch enter a forecast within it.
        history.learn(hints, observations)
        online.finish_batch()
    assert overall['trees'] == len(data) == len(signals)
    better = min(totals[p]['total'] for p in ('screen', 'direct'))
    lower = totals['perfect']['total']
    for policy, stats in totals.items():
        if not reuse:
            assert stats['calls'] >= overall['minimum_calls']
            assert stats['total'] - stats['analysis'] - stats['wrong_cost'] >= overall['minimum_us']
        if policy not in REORDER:
            assert stats['total'] == lower + stats['wrong_cost'] + stats['analysis']
            assert better - lower == min(stats['possible_direct'], stats['possible_screen'])
    emit(scope=scope, phases=phases, unit=unit, reuse=reuse, **overall)
    for policy, stats in totals.items():
        emit(policy=policy, calls=stats['calls'], tests=stats['tests'], screens=stats['screens'],
             infeasible_calls=stats['infeasible_calls'], infeasible_s=stats['infeasible'] / 1e6,
             wrong_s=stats['wrong_cost'] / 1e6,
             seconds=round(stats['total'] / 1e6, 6), analysis_s=round(stats['analysis'] / 1e6, 6),
             saved_percent=round(100 * (better - stats['total']) / better, 3))


def other_packages(path):
    totals = defaultdict(Counter)
    expected = {(commit, package, m): n for commit, package, paths in packages()
                if package != KIT for n, m in holdout_cases(paths)}
    by_group = defaultdict(Counter)
    with path.open() as stream:
        for row in csv.DictReader(stream):
            group = row['commit'], row['package']
            n = int(row['blocked'])
            assert expected.pop((*group, int(row['mask']))) == n
            assert row['build'] in ('0', '1')
            failed = not int(row['build'])
            assert n or not failed
            totals[n].update(cases=1, failures=int(failed))
            names, fields = code_flags(row)
            for label, flag in [('names', names), ('risk', names or fields)]:
                if flag:
                    totals[n][label + ('_hit' if failed else '_false_alarm')] += 1
            by_group[group].update(missed=int(failed and not (names or fields)),
                                   false_alarm=int(not failed and (names or fields)))
    assert not expected
    emit(packages_at_commits=len(by_group), holdout=totals,
         errors={c[:9] + '/' + p: v for (c, p), v in by_group.items() if v.total()})


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run with assertions enabled')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--pairs', type=Path, default=DATA / 'route-pairs.csv')
    parser.add_argument('--hints', type=Path, default=DATA / 'route-hints.csv')
    parser.add_argument('--other', type=Path)
    parser.add_argument('--scope', choices=['all', 'single', 'double'], default='single')
    parser.add_argument('--unit', choices=['wall', 'cpu'], default='cpu')
    parser.add_argument('--phase', choices=['warm', 'reverse', 'repeat', 'first'], default='warm')
    parser.add_argument('--reuse', action='store_true')
    parser.add_argument('--detail', action='store_true')
    args = parser.parse_args()
    if args.other:
        other_packages(args.other)
    phases = ['reverse', 'repeat'] if args.phase == 'warm' else [args.phase]
    replay(read_csv(args.pairs), read_csv(args.hints), args.scope, phases, args.unit,
           args.reuse, args.detail)
