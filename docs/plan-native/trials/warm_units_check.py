"""Exercise the common selector and two-source Cargo reuse in a private APFS lane."""

import argparse
from itertools import product
import json
from pathlib import Path

from warm_copy import build
from warm_inputs import differences, digest
from warm_units import select


def check_selector():
    needed = set(range(4))
    subsets = [{n for n in needed if mask & (1 << n)} for mask in range(16)]
    for groups in product(subsets, repeat=3):
        for resident in (True, False):
            result = select(needed, dict(enumerate(groups)), resident=resident)
            if result.rebuild != set.intersection(*groups):
                raise AssertionError(result)
            missing = groups[0].copy() if resident else needed.copy()
            for name, hits in result.donors.items():
                if not hits <= missing or not hits.isdisjoint(groups[name]):
                    raise AssertionError(result)
                missing -= hits
            if missing != result.rebuild:
                raise AssertionError(result)


def executables(root, save, artifacts):
    result = {}
    for item in artifacts:
        if item['executable']:
            path = Path(item['executable']).relative_to(root / 'work')
            result[str(path)] = digest(root / save / 'tree' / path)
    if not result:
        raise AssertionError('missing executables')
    return result


def check(root, left, right, both, partial, package):
    check_selector()
    root = root.resolve()
    for name, source in [('left', left), ('right', right)]:
        build(root, source, name, candidates=['main'], package=package, per_unit=True)
    for name, source, count in [('both', both, 0), ('partial', partial, 1)]:
        plan, _, artifacts = build(root, source, name, candidates=['right', 'left'],
                                   package=package, per_unit=True)
        units = plan['units']
        if (not units['take'] or units['floor'] != count
                or sum(not a['fresh'] for a in artifacts) != count):
            raise AssertionError(plan)
        actual = executables(root, name, artifacts)
        cold = 'cold-' + name
        _, _, artifacts = build(root, source, cold, candidates=[], package=package)
        if any(a['fresh'] for a in artifacts):
            raise AssertionError('expected empty target')
        changed = differences(actual, executables(root, cold, artifacts))
        if changed:
            raise AssertionError(sorted(changed))
        print(json.dumps(dict(label=name, matched=len(actual))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ('root', 'left', 'right', 'both', 'partial'):
        parser.add_argument(field, type=Path)
    parser.add_argument('-p', '--package')
    check(**vars(parser.parse_args()))
