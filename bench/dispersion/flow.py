"""Follow simple immutable local names and compare exits from a block.

A shared expression is evidence of possible duplication, never proof of equivalence.
"""

from collections import defaultdict
from pathlib import Path

from predicates import LOGICAL, atom, field, op, ungroup


def leaf(n, negate):
    if n.type == "call_expression":
        callee = n.child_by_field_name("function")
        if field(callee) == ".is_some_and":
            args = n.child_by_field_name("arguments").named_children
            receiver = callee.child_by_field_name("value")
            if receiver.type == "call_expression":
                method = receiver.child_by_field_name("function")
                if field(method) == ".as_ref":
                    receiver = method.child_by_field_name("value")
            if (
                len(args) == 1
                and args[0].type == "closure_expression"
                and field(receiver)
            ):
                body = args[0].child_by_field_name("body")
                params = args[0].child_by_field_name("parameters").named_children
                if (
                    field(body)
                    and len(params) == 1
                    and body.child_by_field_name("value").text == params[0].text
                ):
                    return (
                        ("!" if negate else "")
                        + field(receiver)
                        + ".is_some_and("
                        + field(body)
                        + ")"
                    )
        if callee.type == "scoped_identifier":
            return ("!" if negate else "") + callee.text.decode() + "()"
    return atom(n, negate)


def collect(body, attrs):
    chains = []

    def terms(n, negate, env, sources=()):
        n = ungroup(n)
        line = n.start_point.row + 1
        if n.type == "identifier" and n.text in env:
            value, bindings = env[n.text]
            yield from terms(value, negate, bindings, (*sources, line))
        elif n.type == "unary_expression" and n.text.startswith(b"!"):
            yield from terms(n.named_children[-1], not negate, env, sources)
        elif op(n) == ("||" if negate else "&&"):
            for side in ("left", "right"):
                yield from terms(n.child_by_field_name(side), negate, env, sources)
        else:
            token = leaf(n, negate)
            if token:
                yield token, (*sources, line)

    def add(items):
        locations = defaultdict(set)
        for token, lines in items:
            locations[token].update(lines)
        if len(locations) >= 2:
            chains.append((frozenset(locations), dict(locations)))

    def walk(n, env):
        if n.type in {
            "function_item",
            "mod_item",
            "line_comment",
            "block_comment",
            "attribute_item",
        }:
            return
        if n.type == "block":
            bindings = env.copy()
            exits = []
            for child in n.named_children:
                if b"#[cfg(test)]" in attrs(child):
                    continue
                expr = (
                    child.named_children[0]
                    if child.type == "expression_statement"
                    else child
                )
                if expr.type == "if_expression" and not expr.child_by_field_name(
                    "alternative"
                ):
                    actions = expr.child_by_field_name("consequence").named_children
                    if actions:
                        end = actions[-1]
                        if end.type == "expression_statement":
                            end = end.named_children[0]
                        if end.type == "return_expression":
                            exits.extend(
                                terms(
                                    expr.child_by_field_name("condition"),
                                    True,
                                    bindings,
                                )
                            )
                walk(child, bindings)
                if child.type == "let_declaration":
                    pattern = child.child_by_field_name("pattern")
                    value = child.child_by_field_name("value")
                    if pattern.type == "identifier":
                        if value is not None and not any(
                            p.type == "mutable_specifier" for p in child.children
                        ):
                            bindings[pattern.text] = (value, bindings.copy())
                        else:
                            bindings.pop(pattern.text, None)
            add(exits)
            return
        if op(n) in LOGICAL:
            parent = n.parent
            while parent and parent.type == "parenthesized_expression":
                parent = parent.parent
            if not parent or op(parent) != op(n):
                add(terms(n, op(n) == "||", env))
        if n.type == "closure_expression":
            env = env.copy()
            for param in n.child_by_field_name("parameters").named_children:
                env.pop(param.text, None)
        for child in n.named_children:
            walk(child, env)

    walk(body, {})
    return chains


def qualify(functions):
    """Keep a module name for ambiguous free functions. This is not a type checker."""
    modules = defaultdict(set)
    for f in functions:
        if not f.test and not f.method:
            modules[f.name + "()"].add(module(f.file))
    for f in functions:
        normalized = []
        for _, locs in f.flow:
            record = defaultdict(set)
            for token, lines in locs.items():
                name = token.lstrip("!")
                if not name.startswith(".") and name.endswith("()"):
                    parts = name.split("::")
                    short = parts[-1]
                    if len(modules[short]) > 1:
                        where = parts[-2] if len(parts) > 1 else module(f.file)
                        short = where + "::" + short
                    token = ("!" if token.startswith("!") else "") + short
                record[token].update(lines)
            if len(record) >= 2:
                normalized.append((frozenset(record), dict(record)))
        f.flow = normalized


def module(file):
    p = Path(file)
    return p.parent.name if p.stem == "mod" else p.stem
