"""Whole-build baselines and the per_unit_le_pick floor, for compatible graphs."""

from dataclasses import dataclass
import re
import resource
import time


@dataclass
class Selection:
    rebuild: set[str]
    donors: dict[str, set[str]]
    costs: dict[str, int]

    def summary(self):
        return dict(whole=self.costs, floor=len(self.rebuild),
                    take={key: len(value) for key, value in self.donors.items()})


def select(needed, misses, *, resident=True):
    """Prefer the resident, then cover outstanding misses from other builds."""
    if not misses:
        raise ValueError('no compatible builds')
    costs = {name: len(needed & stale) for name, stale in misses.items()}
    remaining = set(needed)
    if resident:
        remaining.intersection_update(next(iter(misses.values())))
    donors = {}
    # Greedy order reduces the number of directories opened. The intersection
    # (and therefore compilation work) is independent of that order.
    while remaining:
        name = min(misses, key=lambda key: len(remaining & misses[key]))
        found = remaining - misses[name]
        if not found:
            break
        donors[name] = found
        remaining -= found
    return Selection(remaining, donors, costs)


def clock():
    children = resource.getrusage(resource.RUSAGE_CHILDREN)
    return time.process_time() + children.ru_utime + children.ru_stime, time.monotonic()


def elapsed(start):
    cpu, wall = clock()
    return dict(cpu=cpu - start[0], wall=wall - start[1])


def named(root, name):
    if not re.fullmatch('[a-z0-9][a-z0-9_-]*', name) or name == 'work':
        raise ValueError(f'invalid cache name: {name}')
    path = root / name
    if path.is_symlink() or (path / 'tree').is_symlink():
        raise ValueError(f'unexpected symlink: {path}')
    return path
