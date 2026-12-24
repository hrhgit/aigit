"""Reproduce the fixed sample, compare unrestricted ranks and verify review records."""

from collections import Counter
from pathlib import Path

from predicates import groups, shared_targets
from scan import CORE, analyze, candidate_pairs, corpus, ranked

REV = "958b6febcb6859124b8e800dc2d25c2801fd98c9"
SCOPES = {
    "agent": CORE,
    "test": "aigit-plus/aigit-test/src",
    "multi": "aigit-pro/aigit-multi/src",
    "crosscheck": "aigit-plus/aigit-crosscheck/src",
    "aigit-graph": "aigit-plus/aigit-graph/src",
    "aigit-bigfile": "aigit-plus/aigit-bigfile/src",
    "aigit-versions": "aigit-pro/aigit-versions/src",
    "aigit-server": "aigit-pro/aigit-server/src",
}


def records(name):
    for line in Path(__file__).with_name(name).read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            yield line.split("\t")


def measures(tp, fp, pos, neg):
    return {
        "tp": tp,
        "fp": fp,
        "fn": pos - tp,
        "tn": neg - fp,
        "precision": tp / (tp + fp) if tp + fp else None,
        "recall": tp / pos if pos else None,
        "fpr": fp / neg if neg else None,
    }


def site(f, pos):
    file, line = pos.split(":")
    return f.file == file + ".rs" and f.start <= int(line) <= f.end


def samples(pairs):
    functions = {f.key: f for a, b, _ in pairs for f in (a, b)}
    labels = {}
    for i, (truth, x, y, _why) in enumerate(records("cases.tsv"), 1):
        keys = []
        for position in (x, y):
            (key,) = [key for key, f in functions.items() if site(f, position)]
            keys.append(key)
        pair = tuple(sorted(keys))
        if pair in labels:
            raise ValueError(pair)
        labels[pair] = (i, int(truth))
    cases = [row for row in pairs if (row[0].key, row[1].key) in labels]
    if len(cases) != len(labels):
        raise ValueError("sample pair unavailable")
    return cases, labels


def evaluate(pairs):
    cases, labels = samples(pairs)
    pos = sum(t for i, t in labels.values())
    neg = len(cases) - pos
    print(
        "Method | selected | TP FP FN TN | precision recall FPR | cutoff tie | sample IDs | all positive scores | best-score ties | global ranks of known positives (ties shown)"
    )
    for method in cases[0][2]:
        ordered = ranked(cases, method)
        pick = ordered[:7]
        tp = sum(labels[a.key, b.key][1] for a, b, _ in pick)
        m = measures(tp, len(pick) - tp, pos, neg)
        tied = len(ordered) > 7 and ordered[6][2][method] == ordered[7][2][method]
        freq = Counter(s[method] for a, b, s in pairs if s[method] > 0)
        ranks = {}
        start = 1
        for value in sorted(freq, reverse=True):
            stop = start + freq[value] - 1
            ranks[value] = str(start) if start == stop else f"{start}-{stop}"
            start = stop + 1
        hits = {
            labels[a.key, b.key][0]: ranks.get(s[method], "-")
            for a, b, s in cases
            if labels[a.key, b.key][1]
        }
        print(
            method,
            len(pick),
            *[m[k] for k in ("tp", "fp", "fn", "tn")],
            *[
                f"{m[k]:.1%}" if m[k] is not None else "-"
                for k in ("precision", "recall", "fpr")
            ],
            tied,
            [labels[a.key, b.key][0] for a, b, s in pick],
            sum(freq.values()),
            freq[max(freq)] if freq else 0,
            [hits[i] for i in sorted(hits)],
            sep=" | ",
        )


def reviewed_groups(tag, method, found, by_key):
    review = {}
    for scope, mode, decision, atoms, locations, why in records("review.tsv"):
        if scope == tag and mode in {method, "both"}:
            if (
                (atoms, locations) in review
                or not why
                or decision not in {"命中", "误报", "重叠"}
            ):
                raise ValueError((tag, atoms, locations))
            review[atoms, locations] = decision
    counts = Counter()
    support = Counter()
    order = []
    for tokens, sites in found:
        loc = " ".join(
            k + "@" + ",".join(map(str, v)) for k, v in sorted(sites.items())
        )
        verdict = review.pop((" ".join(tokens), loc))
        n = len(shared_targets(tokens, sites, by_key))
        support[n, verdict] += 1
        order.append((n, verdict))
        counts[verdict] += 1
    if review:
        raise ValueError(("unmatched review", tag, method, review))
    print(
        tag,
        method,
        len(found),
        dict(counts),
        "by common targets",
        dict(sorted(support.items())),
    )
    if tag == "agent" and method == "flow":
        for name, seq in [
            ("initial", order),
            ("by calls", sorted(order, key=lambda row: -row[0])),
        ]:
            print(
                name,
                "first 5 and 10 groups",
                *[dict(Counter(v for _, v in seq[:k])) for k in (5, 10)],
            )
    return counts


def verify(pairs):
    annotations = list(records("ranked.tsv"))
    entries = ranked(pairs, "combined")
    n = len(annotations)
    if n != 20 or entries[n - 1][2]["combined"] == entries[n][2]["combined"]:
        raise ValueError("unexpected ranked sample or tied cutoff")
    for row, (a, b, _scores) in zip(annotations, entries[:n], strict=True):
        if row[:2] != [a.key, b.key] or not row[3] or row[2] not in {"命中", "误报"}:
            raise ValueError((a.key, b.key, row))
    print("combined", n, dict(Counter(row[2] for row in annotations)))
    live = {f.key: f for a, b, _ in pairs for f in (a, b)}
    for method in ("predicate", "flow"):
        result = groups(pairs, method)
        if result != groups(candidate_pairs(list(live.values()), method), method):
            raise ValueError("indexed and exhaustive results differ")
        reviewed_groups("agent", method, result, live)
    external = Counter()
    for tag, scope in SCOPES.items():
        if tag == "agent":
            continue
        fs, _ = corpus(REV, scope)
        external.update(
            reviewed_groups(
                tag,
                "flow",
                groups(candidate_pairs(fs, "flow"), "flow"),
                {f.key: f for f in fs},
            )
        )
    print("other plugins", dict(external))


if __name__ == "__main__":
    info, _, pairs = analyze(REV, CORE)
    print(info)
    evaluate(pairs)
    verify(pairs)
