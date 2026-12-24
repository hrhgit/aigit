"""Replay previously reviewed locations through the real aigit-review binary."""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
REV = "958b6febcb6859124b8e800dc2d25c2801fd98c9"
SOURCES = ("crates", "aigit-plus", "aigit-pro", "aigit-integrations")
SCOPES = {
    "agent": "aigit-plus/aigit-agent/src/core/",
    "test": "aigit-plus/aigit-test/src/",
    "multi": "aigit-pro/aigit-multi/src/",
    "aigit-graph": "aigit-plus/aigit-graph/src/",
    "aigit-bigfile": "aigit-plus/aigit-bigfile/src/",
}


def snapshot(binary):
    """Keep the caller's worktree and index out of the baseline."""
    with tempfile.TemporaryDirectory() as directory:
        subprocess.run(["git", "init", "-q", directory], check=True)
        archive = subprocess.check_output(["git", "archive", REV, *SOURCES], cwd=ROOT)
        subprocess.run(["tar", "-xf", "-"], cwd=directory, input=archive, check=True)
        output = subprocess.check_output([binary, "-C", directory, "--all", "--json"])
    report = json.loads(output)
    if not report["ok"] or report["skipped"]:
        raise ValueError(report["skipped"])
    return report


def rows(name):
    for line in (HERE / name).read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            yield line.split("\t")


def locations(text, prefix=""):
    # Require the original function start and all recorded lines, even
    # when multiple sites share a file or a statement spans several lines.
    for item in text.split():
        site, spans = item.rsplit("@", 1)
        path, function_line, _ = site.split(":", 2)
        for span in spans.split(","):
            lo, _, hi = span.partition("-")
            for line in range(int(lo), int(hi or lo) + 1):
                yield prefix + path, int(function_line), line


def audit(report):
    # Every source location must be found in the same group of the same kind.
    idx = defaultdict(set)
    kinds = Counter()
    for i, group in enumerate(report["findings"]):
        kind = group["kind"]
        kinds[kind] += 1
        for site in group["sites"]:
            for span in site["evidence"]:
                for line in range(span["line"], span["end_line"] + 1):
                    for start in (None, site["function_line"]):
                        idx[kind, site["path"], start, line].add(i)

    def covered(kind, points):
        return bool(set.intersection(*(idx[kind, *point] for point in points)))

    def sample(point):
        path, line = point.split(":")
        return SCOPES["agent"] + path + ".rs", None, int(line)

    results = defaultdict(Counter)
    misses = []

    def record(name, label, found, where):
        results[name][label, found] += 1
        if (label == "命中" and not found) or (label == "负例" and found):
            misses.append((name, label, where))

    for truth, a, b, _ in rows("cases.tsv"):
        found = covered("condition", [sample(a), sample(b)])
        record("开发样本", "命中" if int(truth) else "负例", found, (a, b))
    for scope, method, verdict, rule, sites, _ in rows("review.tsv"):
        if method in ("flow", "both"):
            found = covered("condition", locations(sites, SCOPES[scope]))
            record("原条件组", verdict, found, (scope, rule))
    for method, num, verdict, sites, _ in rows("next/review.tsv"):
        kind = {"flow": "condition", "runs": "statements", "updates": "updates"}[method]
        record(method, verdict, covered(kind, locations(sites)), num)

    print(REV, report["stats"], dict(kinds))
    for name, counts in results.items():
        print(name, " ".join(
            f"{label} {counts[label, True]}/{counts[label, True] + counts[label, False]}"
            for label in ("命中", "负例", "误报", "重叠")
            if counts[label, True] + counts[label, False]
        ))
    if misses:
        raise SystemExit(f"样本与预期不符 {misses}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", default=ROOT / "target/release/aigit-review", type=Path)
    audit(snapshot(parser.parse_args().bin.resolve()))
