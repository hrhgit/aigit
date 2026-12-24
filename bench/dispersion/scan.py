"""Collect evidence for pairs of Rust functions in a Git tree. Run from the repo root."""

from __future__ import annotations

import argparse
import io
import itertools
import json
import math
import re
import subprocess
import sys
import tarfile
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path

import flow
import tree_sitter_rust
from predicates import condition, groups, overlaps, shared_targets
from tree_sitter import Language, Parser

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from logic_dispersion_probe import DECISION, TERMS

CORE = "aigit-plus/aigit-agent/src/core"
PARSER = Parser(Language(tree_sitter_rust.language()))
MUTATORS = {
    "clear",
    "push",
    "insert",
    "extend",
    "retain",
    "retain_mut",
    "take",
    "remove",
    "clone_from",
    "get_mut",
    "entry",
    "iter_mut",
    "append",
}
BOILERPLATE = {
    "as_ref",
    "as_mut",
    "as_str",
    "as_deref",
    "iter",
    "into_iter",
    "cloned",
    "clone",
    "filter",
    "map",
    "map_or",
    "any",
    "all",
    "is_some_and",
    "is_none_or",
    "and_then",
    "unwrap",
    "ok",
    "len",
    "contains",
    "Some",
    "Ok",
    "Err",
    "is_some",
    "is_none",
    "is_empty",
    "get",
}


COMMON = (
    BOILERPLATE
    | MUTATORS
    | {
        "default",
        "contains_key",
        "values",
        "keys",
        "values_mut",
        "find",
        "new",
        "from",
        "to_string",
        "read",
        "write",
        "open",
    }
)


@dataclass
class Function:
    file: str
    name: str
    start: int
    end: int
    method: bool
    test: bool
    root: bool
    nearby: set = field(default_factory=set)
    callers: set = field(default_factory=set)
    useful: set = field(default_factory=set)
    flow: list = field(default_factory=list)
    chains: list = field(default_factory=list)
    words: set = field(default_factory=set)
    reads: set = field(default_factory=set)
    writes: set = field(default_factory=set)
    guards: set = field(default_factory=set)
    calls: set = field(default_factory=set)
    tests: set = field(default_factory=set)
    evidence: dict = field(default_factory=lambda: defaultdict(set))

    @property
    def key(self):
        return f"{self.file}:{self.start}:{self.name}"


def run(*argv):
    return subprocess.check_output(argv)


def attrs(node):
    result = set()
    p = node.prev_named_sibling
    while p and p.type in {"attribute_item", "line_comment", "block_comment"}:
        if p.type == "attribute_item":
            result.add(re.sub(rb"\s+", b"", p.text))
        p = p.prev_named_sibling
    return result


def parse(file, src):
    tree = PARSER.parse(src)
    if tree.root_node.has_error:
        raise ValueError(f"Rust parse error in {file}")
    test_file = (
        Path(file).stem == "tests"
        or Path(file).stem.endswith("_tests")
        or "tests" in Path(file).parts
        or Path(file).stem.startswith("test_")
    )

    def walk(n, test):
        markers = attrs(n)
        root = b"#[test]" in markers
        test = test or root or b"#[cfg(test)]" in markers
        if n.type == "function_item":
            body = n.child_by_field_name("body")
            name = n.child_by_field_name("name").text.decode()
            method = any(
                t.type == "self_parameter"
                for t in n.child_by_field_name("parameters").named_children
            )
            f = Function(
                file,
                name,
                n.start_point.row + 1,
                n.end_point.row + 1,
                method,
                test,
                root,
            )
            if not test:
                for line in body.text.decode().splitlines():
                    if DECISION.search(line):
                        f.words.update(
                            k for k, pat in TERMS.items() if re.search(pat, line)
                        )
                visit(body, f)
                f.flow = flow.collect(body, attrs)
            yield f
        elif n.type in {
            "mod_item",
            "impl_item",
            "trait_item",
            "source_file",
            "declaration_list",
        }:
            for child in n.named_children:
                yield from walk(child, test)

    return list(walk(tree.root_node, test_file))


def visit(n, f, guard=False, write=False):
    if n.type in {
        "attribute_item",
        "line_comment",
        "block_comment",
        "string_literal",
        "raw_string_literal",
        "function_item",
        "mod_item",
    }:
        return
    if n.type in {
        "expression_statement",
        "let_declaration",
    } and b"#[cfg(test)]" in attrs(n):
        return
    if n.type == "binary_expression":
        condition(n, f)
        guard |= n.child_by_field_name("operator").text in {
            b"==",
            b"!=",
            b"<",
            b">",
            b"<=",
            b">=",
            b"&&",
            b"||",
        }
    if n.type == "unary_expression" and n.text.startswith(b"!"):
        guard = True
    line = n.start_point.row + 1
    if n.type == "field_expression":
        name = n.child_by_field_name("field")
        value = n.child_by_field_name("value")
        attr = name.text.decode()
        call = (
            n.parent.type == "call_expression"
            and n.parent.child_by_field_name("function") == n
        )
        if call:
            if guard and attr not in BOILERPLATE:
                f.guards.add(attr + "()")
                f.evidence[attr + "()"].add(name.start_point.row + 1)
            visit(value, f, guard, attr in MUTATORS)
        else:
            token = "." + attr
            (f.writes if write else f.reads).add(token)
            if guard and not write:
                f.guards.add(token)
            f.evidence[token].add(name.start_point.row + 1)
            visit(value, f, guard)
        return
    if n.type == "call_expression" and guard:
        callee = n.child_by_field_name("function")
        if callee.type in {"identifier", "scoped_identifier"}:
            name = callee.text.decode().split("::")[-1]
            if name not in BOILERPLATE:
                f.guards.add(name + "()")
                f.evidence[name + "()"].add(line)
    if n.type in {"identifier", "scoped_identifier"} and guard:
        val = n.text.decode()
        if (
            val.isupper() or "::" in val and val.split("::")[-1][:1].isupper()
        ) and val != "None":
            f.guards.add(val)
            f.evidence[val].add(line)
    if n.type in {"if_expression", "while_expression", "match_expression"}:
        for child in n.named_children:
            visit(
                child,
                f,
                child
                in (n.child_by_field_name("condition"), n.child_by_field_name("value")),
            )
        return
    if n.type in {"assignment_expression", "compound_assignment_expr"}:
        visit(n.child_by_field_name("left"), f, guard, True)
        visit(n.child_by_field_name("right"), f, guard)
        return
    for child in n.named_children:
        visit(child, f, guard)


def graph_edges(by_file, entries):
    index = defaultdict(list)
    for group in by_file.values():
        for f in group:
            if not f.test:
                index[f.name, f.method].append(f)
    flow.qualify([f for fs in by_file.values() for f in fs])
    for entry in entries:
        if entry["status"] != "ok":
            raise ValueError(entry["path"])
        group = by_file[entry["path"]]
        for ref in entry["refs"]:
            if ref["kind"] != "call":
                continue
            targets = index[ref["name"], ref.get("form") == "method"]
            if len(targets) != 1:
                continue
            for line in ref["lines"]:
                for f in group:
                    if f.start <= line <= f.end:
                        f.calls.add(targets[0].key)
                        if ref["name"] not in COMMON:
                            f.useful.add(targets[0].key)
                        f.evidence[targets[0].key].add(line)


def graph_context(functions):
    live = {f.key: f for f in functions}
    for f in functions:
        f.nearby = f.useful.copy()
        for target in f.useful:
            live[target].callers.add(f.key)
            f.nearby.update(live[target].useful)
        f.nearby.discard(f.key)


def corpus(rev, scope):
    sha = run("git", "rev-parse", "--verify", rev + "^{commit}").decode().strip()
    raw = run("git", "archive", "--format=tar", sha, "--", scope)
    by_file = {}
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        for item in archive:
            if item.isfile() and item.name.endswith(".rs"):
                rel = item.name[len(scope) + 1 :]
                by_file[item.name] = parse(rel, archive.extractfile(item).read())
    if not by_file:
        raise ValueError(scope)
    query = ["aigit", "graph", "--commit", sha]
    for name in sorted(by_file):
        query.extend(["--path", name])
    graph = json.loads(run(*query))
    if graph["commit"] != sha or {p["path"] for p in graph["paths"]} != set(by_file):
        raise ValueError("graph scope or version mismatch")
    graph_edges(by_file, graph["paths"])
    functions = [f for group in by_file.values() for f in group]
    live = {f.key: f for f in functions if not f.test}
    graph_context(list(live.values()))
    roots = [f for f in functions if f.root]
    for root in roots:
        stack = list(root.calls)
        while stack:
            f = live[stack.pop()]
            if root.key not in f.tests:
                f.tests.add(root.key)
                stack.extend(f.calls)
    return sorted(live.values(), key=lambda f: f.key), {
        "commit": sha,
        "parser": graph["parser_version"],
        "files": len({f.file for f in live.values()}),
        "functions": len(live),
        "edges": sum(len(f.calls) for f in live.values()),
        "test_roots": len(roots),
        "test_reached": sum(bool(f.tests) for f in live.values()),
    }


def history(sha, scope):
    log = run(
        "git",
        "log",
        "--no-merges",
        "--no-renames",
        "--format=@@%H",
        "--name-only",
        sha,
        "--",
        scope,
    ).decode()
    changes = defaultdict(set)
    for item in log.split("@@")[1:]:
        commit, *files = item.splitlines()
        for path in files:
            if path.endswith(".rs"):
                changes[path[len(scope) + 1 :]].add(commit)
    return changes


def cosine(a, b):
    return len(a & b) / math.sqrt(len(a) * len(b)) if a and b else 0.0


def scores(a, b, hist):
    # Each shared input to a condition is one clue, regardless of polarity.
    shared = a.guards & b.guards
    guard = cosine(a.guards, b.guards)
    graph = cosine(a.calls, b.calls)
    state = cosine(a.reads | a.writes, b.reads | b.writes)
    common_writes = a.writes & b.writes
    git = cosine(hist.get(a.file, set()), hist.get(b.file, set()))
    tests = cosine(a.tests, b.tests)
    structural = [
        name for name in shared if name.startswith(".") or name.endswith("()")
    ]
    combined = 0.0
    if len(structural) >= 2 or (structural and common_writes):
        combined = (
            (len(structural) + len(common_writes)) * (1 + guard)
            + graph
            + state
            + git
            + tests
        )
    predicate = max(map(len, overlaps(a, b)), default=0)
    expanded = max(map(len, overlaps(a, b, "flow")), default=0)
    filtered = len(a.useful & b.useful) * cosine(a.useful, b.useful)
    return {
        "keyword": cosine(a.words, b.words),
        "graph": graph,
        "state": state,
        "guards": guard,
        "history": git,
        "tests": tests,
        "combined": combined,
        "predicate": predicate,
        "filtered": filtered,
        "graph_guard": filtered * len(shared),
        "flow": expanded,
        "callers": len(a.callers & b.callers) * cosine(a.callers, b.callers),
        "two_hops": len(a.nearby & b.nearby) * cosine(a.nearby, b.nearby),
    }


def evidence(a, b, hist):
    keys = (
        (a.guards & b.guards)
        | (a.calls & b.calls)
        | ((a.reads | a.writes) & (b.reads | b.writes))
    )
    fragments = [
        {"atoms": sorted(rule), "left": sorted(l), "right": sorted(r)}
        for rule, (l, r) in overlaps(a, b).items()
    ]
    expanded = [
        {"atoms": sorted(rule), "left": sorted(l), "right": sorted(r)}
        for rule, (l, r) in overlaps(a, b, "flow").items()
    ]
    return {
        "fragments": fragments,
        "expanded": expanded,
        "common_callers": sorted(a.callers & b.callers),
        "within_two_calls": sorted(a.nearby & b.nearby),
        "filtered_calls": sorted(a.useful & b.useful),
        "conditions": sorted(a.guards & b.guards),
        "calls": sorted(a.calls & b.calls),
        "writes": [
            sorted(a.writes & (b.writes | b.reads)),
            sorted(b.writes & (a.writes | a.reads)),
        ],
        "reads": sorted(a.reads & b.reads),
        "tests": sorted(a.tests & b.tests),
        "commits": sorted(hist[a.file] & hist[b.file]),
        "lines": {
            k: [sorted(a.evidence[k]), sorted(b.evidence[k])] for k in sorted(keys)
        },
    }


def candidate_pairs(live, method):
    """Index token pairs to avoid all-against-all comparison for rule reports."""
    seen = set()
    index = defaultdict(set)
    for i, f in enumerate(live):
        chains = f.flow if method == "flow" else f.chains
        for rule, _ in chains:
            for key in itertools.combinations(sorted(rule), 2):
                for j in index[key]:
                    if (j, i) in seen or live[j].file == f.file:
                        continue
                    seen.add((j, i))
                    yield live[j], f, {method: True}
                index[key].add(i)


def analyze(rev, scope):
    live, info = corpus(rev, scope)
    hist = history(info["commit"], scope)
    pairs = [
        (a, b, scores(a, b, hist))
        for a, b in itertools.combinations(live, 2)
        if a.file != b.file
    ]
    info["pairs"] = len(pairs)
    return info, hist, pairs


def ranked(pairs, method):
    return sorted(
        (p for p in pairs if p[2][method] > 0),
        key=lambda p: (-p[2][method], p[0].key, p[1].key),
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--commit", default="HEAD")
    parser.add_argument("--scope", default=CORE)
    parser.add_argument(
        "--method",
        default="combined",
        choices=[
            "keyword",
            "graph",
            "state",
            "guards",
            "history",
            "tests",
            "combined",
            "predicate",
            "filtered",
            "graph_guard",
            "flow",
            "callers",
            "two_hops",
            "groups",
            "flow_groups",
        ],
    )
    parser.add_argument(
        "--by-calls",
        action="store_true",
        help="Sort rule groups by shared graph targets on the reported lines",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if args.by_calls and args.method not in {"groups", "flow_groups"}:
        parser.error("--by-calls requires groups or flow_groups")
    scope = args.scope.rstrip("/")
    if args.method in {"groups", "flow_groups"}:
        live, info = corpus(args.commit, scope)
        method = "flow" if args.method == "flow_groups" else "predicate"
        result = groups(candidate_pairs(live, method), method)
        print(json.dumps(dict(**info, groups=len(result))), file=sys.stderr)
        by_key = {f.key: f for f in live}
        annotated = [
            (atoms, sites, shared_targets(atoms, sites, by_key))
            for atoms, sites in result
        ]
        if args.by_calls:
            annotated.sort(key=lambda row: -len(row[2]))
        for atoms, sites, targets in annotated:
            if args.json:
                print(
                    json.dumps(
                        {"atoms": atoms, "sites": sites, "shared_targets": targets},
                        ensure_ascii=False,
                    )
                )
            else:
                print(
                    f"[{len(targets)}]",
                    " / ".join(atoms),
                    *(f"{k}@{','.join(map(str, lines))}" for k, lines in sites.items()),
                )
        return
    info, hist, pairs = analyze(args.commit, scope)
    result = ranked(pairs, args.method)
    info.update(method=args.method, candidates=len(result))
    print(json.dumps(info, ensure_ascii=False), file=sys.stderr)
    for a, b, s in result:
        detail = evidence(a, b, hist)
        if args.json:
            print(
                json.dumps(
                    dict(left=a.key, right=b.key, scores=s, **detail),
                    ensure_ascii=False,
                )
            )
        else:
            print(
                f"{s[args.method]:.3f}",
                a.key,
                b.key,
                *detail["conditions"],
                *detail["writes"],
            )


if __name__ == "__main__":
    main()
