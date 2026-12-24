"""Compare reviewed flow groups with the working tree, including new Rust files."""

from collections import Counter
from pathlib import Path

import flow
from evaluate import SCOPES, records
from predicates import groups
from scan import candidate_pairs, parse


def locations(keys):
    # Ignore changing line numbers. Never reuse a verdict for a new caller.
    return {(key.split(":")[0], key.split("@")[0].split(":")[-1]) for key in keys}


def reviewed():
    result = {}
    for tag, method, verdict, rule, sites, _ in records("review.tsv"):
        if method in {"both", "flow"}:
            result.setdefault(tag, {})[rule] = (verdict, locations(sites.split()))
    return result


def classify(old, rule, sites):
    if rule in old:
        verdict, original = old[rule]
        if locations(sites) <= original:
            return verdict
    return "待复核"


def current(scope):
    if not scope.is_dir():
        raise FileNotFoundError(scope)
    functions = [
        f
        for path in sorted(scope.rglob("*.rs"))
        for f in parse(path.relative_to(scope).as_posix(), path.read_bytes())
    ]
    flow.qualify(functions)
    live = sorted((f for f in functions if not f.test), key=lambda f: f.key)
    return {
        " ".join(rule): sites
        for rule, sites in groups(candidate_pairs(live, "flow"), "flow")
    }


def main():
    for tag, old in reviewed().items():
        hits = sum(verdict == "命中" for verdict, _ in old.values())
        if not hits:
            continue
        found = current(Path(SCOPES[tag]))
        labels = {rule: classify(old, rule, sites) for rule, sites in found.items()}
        print(
            tag,
            f"原有 {len(old)} 组，命中 {hits} 组",
            f"当前 {len(found)} 组，按原条件和函数分类 {dict(Counter(labels.values()))}",
        )
        for rule, sites in found.items():
            print(" ", labels[rule], rule)
            for name, lines in sorted(sites.items()):
                print("   ", name, lines)


if __name__ == "__main__":
    main()
