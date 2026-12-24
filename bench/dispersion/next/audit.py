"""Verify the reviewed samples against their original source sites and print coverage."""

from __future__ import annotations

import csv
import itertools
import random
from collections import Counter
from pathlib import Path

from discover import REV, scan

HERE = Path(__file__).resolve().parent
VERDICTS = ("命中", "误报", "重叠")


def old_labels():
    # The old table uses short paths relative to each scope.
    scopes = {
        "agent": "aigit-plus/aigit-agent/src/core",
        "test": "aigit-plus/aigit-test/src",
        "multi": "aigit-pro/aigit-multi/src",
        "aigit-graph": "aigit-plus/aigit-graph/src",
        "aigit-bigfile": "aigit-plus/aigit-bigfile/src",
    }
    rows = {}
    for entry in read_tsv(HERE.parent / "review.tsv"):
        tag, mode, verdict, rule, sites, why = entry
        if mode not in {"both", "flow"}:
            continue
        full = tuple(scopes[tag] + "/" + x for x in sites.split())
        rows[rule, full] = (verdict, why)
    return rows


def read_tsv(path):
    with path.open(encoding="utf-8") as f:
        for row in csv.reader(f, delimiter="\t", quoting=csv.QUOTE_NONE):
            if row and not row[0].startswith("#"):
                yield row


def sample(data):
    old = old_labels()
    for method in ("flow", "runs", "updates"):
        rows = data[method]
        if method == "runs":
            # Retain all scan output. Only the manual review is sampled.
            ids = [
                *range(1, 21),
                *sorted(random.Random(958).sample(range(21, len(rows) + 1), 10)),
            ]
        else:
            ids = range(1, len(rows) + 1)
        for i in ids:
            r = rows[i - 1]
            key = (r["signature"], tuple(r["sites"]))
            if method == "flow" and key in old:
                old.pop(key)
                continue
            yield method, i, r
    if old:
        raise ValueError(("baseline drift", old))


def audit(data):
    if data["commit"] != REV:
        raise ValueError("review requires the reference commit")
    by_sample = {"previous": Counter(x[0] for x in old_labels().values())}
    reviewed = []
    for (m, i, row), record in zip(
        sample(data), read_tsv(HERE / "review.tsv"), strict=True
    ):
        name, num, verdict, where, why = record
        if (
            (name, int(num), where) != (m, i, " ".join(row["sites"]))
            or verdict not in VERDICTS
            or not why
        ):
            raise ValueError((m, i, record))
        label = m if m != "runs" else "top20" if i <= 20 else "random10"
        by_sample.setdefault(label, Counter())[verdict] += 1
        reviewed.append((m, i, verdict, row))
    return by_sample, reviewed


def overlap(a, b):
    """How many groups of a have at least one pair of functions in common with b?"""

    def pairs(row):
        keys = sorted({site.split("@")[0] for site in row["sites"]})
        return set(itertools.combinations(keys, 2))

    union = {pair for r in b for pair in pairs(r)}
    return sum(bool(pairs(r) & union) for r in a)


def fixed_cases(data):
    """Match only reported evidence covering both annotated lines."""

    def match(site, pos):
        suffix, line = pos.split(":")
        key, loc = site.split("@")
        if key.split(":")[0] != "aigit-plus/aigit-agent/src/core/" + suffix + ".rs":
            return False
        return any(
            int(s.split("-")[0]) <= int(line) <= int(s.split("-")[-1])
            for s in loc.split(",")
        )

    for method in ("flow", "runs", "updates"):
        scores = Counter()
        for truth, x, y, _ in read_tsv(HERE.parent / "cases.tsv"):
            found = any(
                all(any(match(site, pos) for site in r["sites"]) for pos in (x, y))
                for r in data[method]
            )
            scores[int(truth), found] += 1
        print(
            method,
            "TP FP FN TN",
            *[scores[k] for k in ((1, True), (0, True), (1, False), (0, False))],
        )


def main():
    data = scan(REV)
    counts, reviewed = audit(data)
    print("commit", data["commit"])
    print(
        "packages files functions",
        len(data["packages"]),
        *[
            sum(info[k] for info in data["packages"].values())
            for k in ("files", "functions")
        ],
    )
    print("before consolidation", data["raw"])
    print("package files functions flow same-file same-package cross-package updates")
    for p, info in data["packages"].items():
        print(
            p,
            info["files"],
            info["functions"],
            *[
                sum(
                    p in r["packages"] and (not scope or r["scope"] == scope)
                    for r in data[m]
                )
                for m, scope in (
                    ("flow", ""),
                    ("runs", "file"),
                    ("runs", "package"),
                    ("runs", "cross"),
                    ("updates", ""),
                )
            ],
        )
    print("review", *VERDICTS)
    for k, v in counts.items():
        print(k, *[v[d] for d in VERDICTS])
    print("flow total", counts["previous"] + counts["flow"])
    for x, y in itertools.permutations(("flow", "runs", "updates"), 2):
        print(
            x,
            "sharing function pair with",
            y,
            overlap(data[x], data[y]),
            "/",
            len(data[x]),
        )
    old_hits = [r for r in data["flow"]]
    for m in ("runs", "updates"):
        hits = [r for k, i, v, r in reviewed if k == m and v == "命中"]
        print(
            m,
            "reviewed hits outside all flow pairs",
            len(hits) - overlap(hits, old_hits),
        )
    fixed_cases(data)


if __name__ == "__main__":
    main()
