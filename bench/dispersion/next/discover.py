"""Find repeated Rust statement runs and same-object field updates across plugins."""

from __future__ import annotations

import argparse
import io
import itertools
import json
import subprocess
import sys
import tarfile
import tomllib
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path

# Reuse the earlier parser's test exclusions and compute the flow baseline unchanged.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scan import PARSER, attrs, candidate_pairs, flow, groups, parse

REV = "958b6febcb6859124b8e800dc2d25c2801fd98c9"
COMMENTS = {"line_comment", "block_comment"}
CONTAINERS = {"source_file", "declaration_list", "mod_item", "impl_item", "trait_item"}
MUTATIONS = {
    "clear",
    "take",
    "remove",
    "insert",
    "retain",
    "retain_mut",
    "append",
    "push",
    "extend",
    "clone_from",
}


def git(*args):
    return subprocess.check_output(["git", *args])


def sources(commit):
    """Use the same manifest and source revision. Never walk the working directory."""
    members = tomllib.loads(git("show", f"{commit}:Cargo.toml").decode())["workspace"][
        "members"
    ]
    roots = [
        p
        for p in members
        if p.startswith(("aigit-plus/", "aigit-pro/", "aigit-integrations/"))
    ]
    archive = git(
        "archive",
        "--format=tar",
        commit,
        "--",
        *[p + "/src" for p in roots],
        *[p + "/Cargo.toml" for p in roots],
    )
    with tarfile.open(fileobj=io.BytesIO(archive)) as bundle:
        names = {}
        for root in roots:
            manifest = tomllib.load(bundle.extractfile(root + "/Cargo.toml"))
            names[root + "/src"] = manifest["package"]["name"]
        for f in bundle:
            if f.isfile() and f.name.endswith(".rs"):
                root, rel = f.name.split("/src/", 1)
                if root + "/src" in names and "testing" not in Path(rel).parts:
                    yield (
                        names[root + "/src"],
                        f.name,
                        rel,
                        bundle.extractfile(f).read(),
                    )


def get(node, key):
    return node.child_by_field_name(key)


def children(node):
    return [x for x in node.named_children if x.type not in COMMENTS]


def blocks(node):
    if node.type in COMMENTS | {
        "function_item",
        "mod_item",
        "macro_invocation",
        "attribute_item",
    }:
        return
    if node.type == "block":
        yield node
    for x in children(node):
        if b"#[cfg(test)]" not in attrs(x):
            yield from blocks(x)


def functions(node, owner=""):
    if b"#[cfg(test)]" in attrs(node) or b"#[test]" in attrs(node):
        return
    if node.type == "function_item":
        yield node, owner
    elif node.type in CONTAINERS:
        if node.type == "impl_item":
            owner = get(node, "type").text.decode()
        for x in children(node):
            yield from functions(x, owner)


def param_types(fn, owner):
    types = {}
    for param in children(get(fn, "parameters")):
        if param.type == "self_parameter":
            types["self"] = owner
        elif param.type == "parameter" and get(param, "pattern").type == "identifier":
            ty = get(param, "type")
            while ty.type == "reference_type":
                ty = get(ty, "type")
            types[get(param, "pattern").text.decode()] = ty.text.decode()
    return types


def tokens(node):
    """Keep calls, fields, operators, literal contents and paths. Number variable uses later."""
    if node.type in COMMENTS:
        return
    if node.type == "identifier":
        p = node.parent
        name = node.text.decode()
        if (
            not name[:1].isupper()
            and p.type
            not in {
                "scoped_identifier",
                "scoped_type_identifier",
                "macro_invocation",
                "token_tree",
                "generic_function",
            }
            and not (p.type == "call_expression" and get(p, "function") == node)
        ):
            yield "$" + name
            return
    if node.type == "self":
        yield "$self"
    elif not node.child_count or node.type.endswith("_literal"):
        yield node.text.decode()
    else:
        for child in node.children:
            yield from tokens(child)


def signature(seq, types):
    names = {}
    result = []
    for token in seq:
        if token.startswith("$"):
            token = names.setdefault(token[1:], f"${len(names)}")
        result.append(token)
    return tuple(result), tuple(types.get(k, "") for k in names)


def compatible(a, b):
    return all(not x or not y or x == y for x, y in zip(a, b, strict=True))


def mutation(statement):
    """Recognize direct sibling field writes and direct field mutation calls."""
    expr = (
        children(statement)[0]
        if statement.type == "expression_statement"
        else statement
    )
    if expr.type in {"assignment_expression", "compound_assignment_expr"}:
        field = get(expr, "left")
    elif expr.type == "call_expression":
        func = get(expr, "function")
        if (
            func.type != "field_expression"
            or get(func, "field").text.decode() not in MUTATIONS
        ):
            return None
        field = get(func, "value")
    else:
        return None
    if field.type != "field_expression":
        return None
    receiver = get(field, "value")
    if receiver.type not in {"field_expression", "self", "identifier"}:
        return None
    return receiver.text, get(field, "field").text


@dataclass
class Block:
    key: str
    types: dict
    starts: list
    ends: list
    statements: list

    def site(self, indices):
        return (self.key, tuple((self.starts[i], self.ends[i]) for i in indices))

    def fragment(self, indices):
        return signature(
            itertools.chain.from_iterable(self.statements[i] for i in indices),
            self.types,
        )


def collect(path, src, runs, changes):
    tree = PARSER.parse(src)
    if tree.root_node.has_error:
        raise ValueError("parse error in " + path)
    for fn, owner in functions(tree.root_node):
        name = get(fn, "name").text.decode()
        key = f"{path}:{fn.start_point.row + 1}:{name}"
        types = param_types(fn, owner)
        for block in blocks(get(fn, "body")):
            stmts = children(block)
            if len(stmts) < 2:
                continue
            # Keep a barrier at test-only or attributed statements.
            seq = [
                None
                if s.type in {"attribute_item", "function_item", "mod_item"} or attrs(s)
                else tuple(tokens(s))
                for s in stmts
            ]
            b = Block(
                key,
                types,
                [s.start_point.row + 1 for s in stmts],
                [s.end_point.row + 1 for s in stmts],
                seq,
            )
            fields = defaultdict(dict)
            for i, s in enumerate(stmts):
                if seq[i] is None:
                    fields.clear()
                    continue
                if i > 0 and seq[i - 1] is not None:
                    sig, ty = b.fragment((i - 1, i))
                    runs[sig].append((b, i - 1, ty))
                event = mutation(s)
                if event:
                    obj, attr = event
                    if attr in fields[obj]:
                        fields[obj].clear()
                    for other, j in fields[obj].items():
                        order = (i, j) if attr < other else (j, i)
                        sig, ty = b.fragment(order)
                        changes[sig].append((b, (j, i), ty))
                    fields[obj][attr] = i


def matches(index, method):
    """Extend repeated runs maximally while preserving cross-statement name bindings."""
    grouped = defaultdict(set)
    for sig, occurrences in index.items():
        for (a, i, x), (b, j, y) in itertools.combinations(occurrences, 2):
            if a.key == b.key or not compatible(x, y):
                continue
            if method == "updates":
                grouped[sig].update([a.site(i), b.site(j)])
                continue
            k = 2
            best = sig
            while i + k < len(a.statements) and j + k < len(b.statements):
                if not a.statements[i + k] or not b.statements[j + k]:
                    break
                left, tx = a.fragment(range(i, i + k + 1))
                right, ty = b.fragment(range(j, j + k + 1))
                if left != right or not compatible(tx, ty):
                    break
                best = left
                k += 1
            if i and j and a.statements[i - 1] and b.statements[j - 1]:
                left, tx = a.fragment(range(i - 1, i + k))
                right, ty = b.fragment(range(j - 1, j + k))
                if left == right and compatible(tx, ty):
                    continue
            grouped[best].update([a.site(range(i, i + k)), b.site(range(j, j + k))])
    return grouped


def describe(key, spans):
    return key + "@" + ",".join(str(a) if a == b else f"{a}-{b}" for a, b in spans)


def consolidate(raw, method):
    """Merge update pairs for the same functions. Drop fully nested runs."""
    if method == "updates":
        # One report per set of cooperating functions. Keep individual pair evidence.
        clusters = defaultdict(list)
        for sig, sites in raw.items():
            funcs = tuple(sorted({key for key, _ in sites}))
            clusters[funcs].append((sig, sites))
        for funcs, group in clusters.items():
            union = defaultdict(set)
            for _, sites in group:
                for key, spans in sites:
                    union[key].update(spans)
            yield group, [(key, tuple(sorted(union[key]))) for key in funcs]
        return
    seen = defaultdict(list)
    for sig, sites in sorted(raw.items(), key=lambda kv: (-len(kv[0]), kv[0])):
        prev = []
        for key, spans in sites:
            lo, hi = spans[0][0], spans[-1][1]
            prev.append({parent for a, b, parent in seen[key] if a <= lo and hi <= b})
        if set.intersection(*prev):
            continue
        for key, spans in sites:
            seen[key].append((spans[0][0], spans[-1][1], sig))
        yield [(sig, sites)], sites


def results(index, method, packages):
    rows = []
    raw = matches(index, method)
    for group, sites in consolidate(raw, method):
        owners = sorted({packages[key.split(":")[0]] for key, _ in sites})
        same = len({key.split(":")[0] for key, _ in sites}) == 1
        rows.append(
            {
                "method": method,
                "packages": owners,
                "tokens": max(len(sig) for sig, _ in group),
                "scope": "cross" if len(owners) > 1 else "file" if same else "package",
                "sites": [describe(*s) for s in sorted(sites)],
                "signature": " | ".join(sorted(" ".join(sig) for sig, _ in group)),
                "evidence": [
                    {"rule": " ".join(sig), "sites": [describe(*s) for s in sorted(ss)]}
                    for sig, ss in sorted(group)
                ],
            }
        )
    return len(raw), sorted(
        rows,
        key=lambda row: (
            -row["tokens"],
            -len(row["sites"]),
            row["sites"],
            row["signature"],
        ),
    )


def baseline(plugin, fs):
    flow.qualify(fs)
    live = sorted((f for f in fs if not f.test), key=lambda f: f.key)
    rows = groups(candidate_pairs(live, "flow"), "flow")
    return [
        {
            "method": "flow",
            "packages": [plugin],
            "scope": "package",
            "sites": [
                key + "@" + ",".join(map(str, lines)) for key, lines in sites.items()
            ],
            "signature": " ".join(rule),
        }
        for rule, sites in rows
    ]


def scan(commit):
    packages = {}
    fs = defaultdict(list)
    runs, changes = defaultdict(list), defaultdict(list)
    for pkg, path, rel, src in sources(commit):
        packages[path] = pkg
        funcs = parse(rel, src)
        fs.setdefault(pkg, [])
        if any(not f.test for f in funcs):
            for f in funcs:
                f.file = path
            fs[pkg].extend(funcs)
            collect(path, src, runs, changes)
    by_pkg = {
        pkg: {
            "files": len({f.file for f in funcs if not f.test}),
            "functions": sum(not f.test for f in funcs),
        }
        for pkg, funcs in sorted(fs.items())
    }
    before_runs, runs = results(runs, "runs", packages)
    before_updates, updates = results(changes, "updates", packages)
    return {
        "commit": commit,
        "packages": by_pkg,
        "raw": {"runs": before_runs, "updates": before_updates},
        "flow": [row for p in by_pkg for row in baseline(p, fs[p])],
        "runs": runs,
        "updates": updates,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", default=REV)
    args = parser.parse_args()
    data = scan(
        git("rev-parse", "--verify", args.commit + "^{commit}").decode().strip()
    )
    for method in ("flow", "runs", "updates"):
        print(
            method,
            len(data[method]),
            Counter(row["scope"] for row in data[method]),
            file=sys.stderr,
        )
    print(json.dumps(data, ensure_ascii=False))


if __name__ == "__main__":
    main()
