"""Compare atoms within a single Boolean chain. No application vocabulary."""

from collections import defaultdict

LOGICAL = {"&&", "||"}


def op(n):
    if n.type == "binary_expression":
        return n.child_by_field_name("operator").text.decode()
    return None


def ungroup(n):
    while n.type == "parenthesized_expression":
        n = n.named_children[0]
    return n


def field(n):
    if n.type == "field_expression":
        return "." + n.child_by_field_name("field").text.decode()
    return None


def atom(n, negate):
    """Normalize a small subset. Keep literal values, comparison direction and polarity."""
    n = ungroup(n)
    if n.type == "unary_expression" and n.text.startswith(b"!"):
        return atom(n.named_children[-1], not negate)
    token = field(n)
    if n.type == "call_expression":
        callee = n.child_by_field_name("function")
        if callee.type == "field_expression":
            method = field(callee)
            receiver = ungroup(callee.child_by_field_name("value"))
            base = field(receiver)
            if method in {".is_some", ".is_none"} and base:
                token = base + ".is_some()"
                negate ^= method == ".is_none"
            elif method in {
                ".is_empty",
                ".contains",
                ".contains_key",
                ".starts_with",
                ".ends_with",
                ".is_some_and",
                ".is_none_or",
                ".any",
                ".all",
                ".is_ok",
                ".is_err",
                ".is_some",
                ".is_none",
            }:
                if base:
                    arg = n.child_by_field_name("arguments")
                    if arg.named_child_count == 0:
                        token = base + method + "()"
            else:
                token = (base or "") + method + "()"
        elif callee.type in {"identifier", "scoped_identifier"}:
            token = callee.text.decode().split("::")[-1] + "()"
    if op(n) in {"==", "!="}:
        left, right = n.child_by_field_name("left"), n.child_by_field_name("right")
        if field(right):
            left, right = right, left
        value = right.text.decode()
        if field(left) and (
            right.type.endswith("_literal")
            or value.isupper()
            or right.type == "scoped_identifier"
        ):
            token = field(left) + "==" + value
            negate ^= op(n) == "!="
    return ("!" if negate else "") + token if token else None


def terms(n, operator):
    n = ungroup(n)
    if op(n) == operator:
        yield from terms(n.child_by_field_name("left"), operator)
        yield from terms(n.child_by_field_name("right"), operator)
    else:
        ident = atom(n, operator == "||")
        if ident:
            yield ident, n.start_point.row + 1


def condition(n, f):
    operator = op(n)
    if operator not in LOGICAL:
        return
    parent = n.parent
    while parent and parent.type == "parenthesized_expression":
        parent = parent.parent
    if parent and op(parent) == operator:
        return
    items = dict(terms(n, operator))
    if len(items) >= 2:
        f.chains.append((frozenset(items), items))


def overlaps(a, b, method="predicate"):
    xs, ys = (a.flow, b.flow) if method == "flow" else (a.chains, b.chains)
    if not xs or not ys:
        return {}
    found = {}
    for x, left in xs:
        for y, right in ys:
            common = x & y
            if len(common) < 2:
                continue
            if common not in found:
                found[common] = (set(), set())
            l, r = found[common]
            for k in common:
                l.update(left[k] if method == "flow" else [left[k]])
                r.update(right[k] if method == "flow" else [right[k]])
    return found


def groups(pairs, method="predicate"):
    """One row per repeated subcondition, with all supporting functions."""
    grouped = defaultdict(lambda: defaultdict(set))
    for a, b, s in pairs:
        if not s[method]:
            continue
        for rule, (l, r) in overlaps(a, b, method).items():
            grouped[rule][a.key].update(l)
            grouped[rule][b.key].update(r)
    return [
        (sorted(rule), {k: sorted(v) for k, v in sorted(sites.items())})
        for rule, sites in sorted(
            grouped.items(),
            key=lambda row: (-len(row[0]), -len(row[1]), sorted(row[0])),
        )
    ]


def shared_targets(atoms, sites, by_key):
    """Distinct filtered callees named in the rule and seen on its lines at every site."""
    names = {
        a.removesuffix("()").lstrip("!").split("::")[-1].split(".")[-1]
        for a in atoms
        if a.endswith("()")
    }
    targets = []
    for key, lines in sites.items():
        f = by_key[key]
        targets.append(
            {
                t
                for t in f.useful
                if t.split(":")[-1] in names and not f.evidence[t].isdisjoint(lines)
            }
        )
    return sorted(set.intersection(*targets))
