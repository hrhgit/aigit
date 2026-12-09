//! Rust 语法树提取器：调用、宏与 token 树、路径、导入、形参、模式与泛型绑定。

use super::{SKIP_IDENTS, walk};
use crate::model::{RefForm, RefKind};
use crate::parse::{Collector, Scope, line_of, node_text};
use tree_sitter::Node;

pub(super) fn handle_call(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(func) = node.child_by_field_name("function") {
        walk_callee(func, src, out, scope);
    }
    if let Some(args) = node.child_by_field_name("arguments") {
        walk(args, src, out, scope, false);
    }
}

fn walk_callee(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    match node.kind() {
        "identifier" => {
            let name = node_text(node, src);
            if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                out.add_ref_full(
                    name,
                    RefKind::Call,
                    line_of(node),
                    Some(RefForm::Free),
                    None,
                );
            }
        }
        "field_expression" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            if let Some(field) = node.child_by_field_name("field") {
                out.add_ref_full(
                    node_text(field, src),
                    RefKind::Call,
                    line_of(field),
                    Some(RefForm::Method),
                    None,
                );
            }
        }
        "scoped_identifier" => handle_scoped_ident(node, src, out, scope, RefKind::Call),
        "generic_function" => {
            if let Some(f) = node.child_by_field_name("function") {
                walk_callee(f, src, out, scope);
            }
            if let Some(ta) = node.child_by_field_name("type_arguments") {
                walk(ta, src, out, scope, false);
            }
        }
        _ => walk(node, src, out, scope, false),
    }
}

pub(super) fn handle_macro_call(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(m) = node.child_by_field_name("macro") {
        match m.kind() {
            "identifier" => out.add_ref_full(
                node_text(m, src),
                RefKind::Call,
                line_of(m),
                Some(RefForm::Free),
                None,
            ),
            "scoped_identifier" => handle_scoped_ident(m, src, out, scope, RefKind::Call),
            _ => walk(m, src, out, scope, false),
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "token_tree" {
            walk_token_tree(child, src, out, scope);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BraceMode {
    Other,
    ImportList,
    StructLike,
}

pub(super) fn walk_token_tree(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    walk_token_tree_in(node, src, out, scope, BraceMode::Other);
}

fn brace_mode_for(children: &[Node], idx: usize, src: &str, after_colon: bool) -> BraceMode {
    if !node_text(children[idx], src).starts_with('{') {
        return BraceMode::Other;
    }
    if after_colon {
        return BraceMode::ImportList;
    }
    let Some(prev) = idx.checked_sub(1).and_then(|i| children.get(i)) else {
        return BraceMode::Other;
    };
    if prev.kind() != "identifier" {
        return BraceMode::Other;
    }
    let text = node_text(*prev, src);
    if SKIP_IDENTS.contains(&text) {
        return BraceMode::Other;
    }
    let prev2 = idx
        .checked_sub(2)
        .and_then(|i| children.get(i))
        .map(Node::kind);
    if matches!(
        prev2,
        Some(
            "->" | "fn" | "mod" | "trait" | "impl" | "enum" | "struct" | "union" | "for" | "where"
        )
    ) {
        return BraceMode::Other;
    }
    if prev2 == Some("::") || text.chars().next().is_some_and(char::is_uppercase) {
        BraceMode::StructLike
    } else {
        BraceMode::Other
    }
}

fn is_shorthand_field_token(
    in_brace: bool,
    mode: BraceMode,
    prev: Option<Node>,
    next_kind: Option<&str>,
    src: &str,
) -> bool {
    if !in_brace || mode == BraceMode::ImportList {
        return false;
    }
    let prev_ok = prev.is_some_and(|p| {
        matches!(p.kind(), "{" | "," | "mutable_specifier" | "ref" | "mut")
            || (p.kind() == "identifier" && matches!(node_text(p, src), "ref" | "mut"))
    });
    if !prev_ok {
        return false;
    }
    let prev_is_comma = prev.is_some_and(|p| p.kind() == ",");
    next_kind == Some(",")
        || (next_kind == Some("}") && (prev_is_comma || mode == BraceMode::StructLike))
}

fn record_token_ident(
    child: Node,
    name: &str,
    path_segs: &[&str],
    next_is_call: bool,
    out: &mut Collector,
    scope: &Scope,
) {
    let qualifier = (!path_segs.is_empty()).then(|| path_segs.join("::"));
    if child.kind() != "identifier"
        || SKIP_IDENTS.contains(&name)
        || (qualifier.is_none() && scope.is_local(name))
    {
        return;
    }
    if next_is_call {
        let form = if qualifier.is_some() {
            call_form_for_path(None, qualifier.as_deref())
        } else {
            RefForm::Free
        };
        out.add_ref_full(name, RefKind::Call, line_of(child), Some(form), qualifier);
    } else {
        out.add_ref_full(name, RefKind::Value, line_of(child), None, qualifier);
    }
}

fn walk_token_tree_in(
    node: Node,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    mode: BraceMode,
) {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    let in_brace = node_text(node, src).starts_with('{');
    let mut path_segs: Vec<&str> = Vec::new();
    let mut after_dot = false;
    let mut after_colon = false;
    for (idx, &child) in children.iter().enumerate() {
        match child.kind() {
            "line_comment"
            | "block_comment"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "byte_string_literal"
            | "byte_literal" => {}
            "token_tree" | "token_repetition" => {
                let child_mode = if child.kind() == "token_tree" {
                    brace_mode_for(&children, idx, src, after_colon)
                } else {
                    BraceMode::Other
                };
                walk_token_tree_in(child, src, out, scope, child_mode);
                path_segs.clear();
                after_dot = false;
                after_colon = false;
            }
            "." => {
                path_segs.clear();
                after_dot = true;
                after_colon = false;
            }
            "::" => {
                after_dot = false;
                after_colon = true;
            }
            "identifier" | "crate" | "self" | "super" => {
                let name = node_text(child, src);
                let prev = idx.checked_sub(1).and_then(|i| children.get(i)).copied();
                let next_kind = children.get(idx + 1).map(Node::kind);
                let next_is_call = children.get(idx + 1).is_some_and(|n| {
                    n.kind() == "token_tree" && node_text(*n, src).starts_with('(')
                });
                if after_dot {
                    if next_is_call && child.kind() == "identifier" {
                        out.add_ref_full(
                            name,
                            RefKind::Call,
                            line_of(child),
                            Some(RefForm::Method),
                            None,
                        );
                    }
                    path_segs.clear();
                } else if !after_colon
                    && (next_kind == Some(":")
                        || is_shorthand_field_token(in_brace, mode, prev, next_kind, src))
                {
                    path_segs.clear();
                } else {
                    if !after_colon {
                        path_segs.clear();
                    }
                    record_token_ident(child, name, &path_segs, next_is_call, out, scope);
                    if next_kind == Some("::") {
                        path_segs.push(name);
                    } else {
                        path_segs.clear();
                    }
                }
                after_dot = false;
                after_colon = false;
            }
            _ => {
                path_segs.clear();
                after_dot = false;
                after_colon = false;
            }
        }
    }
}

pub(super) fn handle_scoped_ident(
    node: Node,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    leaf_kind: RefKind,
) {
    let path_node = node.child_by_field_name("path");
    if let Some(path) = path_node {
        walk_path_prefix(path, src, out, scope);
    }
    if let Some(name) = node.child_by_field_name("name") {
        let text = node_text(name, src);
        if !SKIP_IDENTS.contains(&text) {
            let qualifier = path_node.and_then(|p| extract_rust_qualifier(p, src));
            let form = if leaf_kind == RefKind::Call {
                Some(call_form_for_path(path_node, qualifier.as_deref()))
            } else {
                None
            };
            out.add_ref_full(text, leaf_kind, line_of(name), form, qualifier);
        }
    }
}

/// 根据限定路径的末尾段判断 Rust `a::b::foo()` 是类型关联调用（`Assoc`）还是模块路径自由调用（`Free`）。
fn call_form_for_path(path_node: Option<Node>, qualifier: Option<&str>) -> RefForm {
    if let Some(p) = path_node
        && matches!(
            p.kind(),
            "generic_type" | "generic_type_with_turbofish" | "bracketed_type"
        )
    {
        return RefForm::Assoc;
    }
    if let Some(last) = qualifier.and_then(|q| q.rsplit("::").next())
        && (last == "Self" || last.chars().next().is_some_and(char::is_uppercase))
    {
        return RefForm::Assoc;
    }
    RefForm::Free
}

/// 从路径 AST 节点拼出不含泛型参数的规整限定路径（如 `crate::slots`、`std::fs::File`、`Foo`）。
fn extract_rust_qualifier(node: Node, src: &str) -> Option<String> {
    match node.kind() {
        "identifier" | "type_identifier" | "crate" | "self" | "super" | "metavariable" => {
            let t = node_text(node, src).trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            let head = node
                .child_by_field_name("path")
                .and_then(|p| extract_rust_qualifier(p, src));
            let tail = node
                .child_by_field_name("name")
                .and_then(|n| extract_rust_qualifier(n, src));
            match (head, tail) {
                (Some(h), Some(t)) => Some(format!("{h}::{t}")),
                (None, Some(t)) => Some(t),
                (Some(h), None) => Some(h),
                (None, None) => None,
            }
        }
        "generic_type" | "generic_type_with_turbofish" => node
            .child_by_field_name("type")
            .and_then(|t| extract_rust_qualifier(t, src)),
        _ => None,
    }
}

fn walk_path_prefix(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    match node.kind() {
        "identifier" | "type_identifier" => {
            let text = node_text(node, src);
            if !SKIP_IDENTS.contains(&text) && !scope.is_local(text) {
                let kind = if node.kind() == "type_identifier"
                    || text.chars().next().is_some_and(char::is_uppercase)
                {
                    RefKind::Type
                } else {
                    RefKind::Value
                };
                out.add_ref(text, kind, line_of(node));
            }
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(p) = node.child_by_field_name("path") {
                walk_path_prefix(p, src, out, scope);
            }
            if let Some(n) = node.child_by_field_name("name") {
                walk_path_prefix(n, src, out, scope);
            }
        }
        "generic_type" | "generic_type_with_turbofish" => {
            if let Some(ty) = node.child_by_field_name("type") {
                walk_path_prefix(ty, src, out, scope);
            }
            if let Some(ta) = node.child_by_field_name("type_arguments") {
                walk(ta, src, out, scope, false);
            }
        }
        "bracketed_type" => walk(node, src, out, scope, false),
        _ => {}
    }
}

pub(super) fn walk_use(node: Node, src: &str, out: &mut Collector) {
    walk_use_with(node, src, out, None);
}

fn join_prefix(base: Option<&str>, seg: Option<String>) -> Option<String> {
    match (base, seg) {
        (Some(b), Some(s)) if !b.is_empty() && !s.is_empty() => Some(format!("{b}::{s}")),
        (Some(b), _) if !b.is_empty() => Some(b.to_string()),
        (_, Some(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn walk_use_with(node: Node, src: &str, out: &mut Collector, prefix: Option<&str>) {
    match node.kind() {
        "identifier" => {
            let text = node_text(node, src);
            if !SKIP_IDENTS.contains(&text) {
                out.add_ref_full(
                    text,
                    RefKind::Import,
                    line_of(node),
                    None,
                    prefix.map(str::to_string),
                );
            }
        }
        "use_as_clause" => {
            if let Some(path) = node.child_by_field_name("path") {
                walk_use_with(path, src, out, prefix);
            }
        }
        "scoped_identifier" => {
            let next = if let Some(path) = node.child_by_field_name("path") {
                walk_use_with(path, src, out, prefix);
                join_prefix(prefix, extract_rust_qualifier(path, src))
            } else {
                prefix.map(str::to_string)
            };
            if let Some(name) = node.child_by_field_name("name") {
                walk_use_with(name, src, out, next.as_deref());
            }
        }
        "scoped_use_list" => {
            let next = if let Some(path) = node.child_by_field_name("path") {
                walk_use_with(path, src, out, prefix);
                join_prefix(prefix, extract_rust_qualifier(path, src))
            } else {
                prefix.map(str::to_string)
            };
            if let Some(list) = node.child_by_field_name("list") {
                walk_use_with(list, src, out, next.as_deref());
            }
        }
        "use_wildcard" | "use_list" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_use_with(child, src, out, prefix);
            }
        }
        _ => {}
    }
}

pub(super) fn walk_fn_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if child.kind() == "parameter" {
            if let Some(ty) = child.child_by_field_name("type") {
                walk(ty, src, out, scope, false);
            }
            if let Some(pat) = child.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            }
        }
    }
}

pub(super) fn bind_closure_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if child.kind() == "parameter" {
            if let Some(ty) = child.child_by_field_name("type") {
                walk(ty, src, out, scope, false);
            }
            if let Some(pat) = child.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            }
        } else {
            bind_pattern(child, src, out, scope);
        }
    }
}

pub(super) fn bind_pattern(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    match node.kind() {
        "identifier" => scope.bind(node_text(node, src)),
        "scoped_identifier" => handle_scoped_ident(node, src, out, scope, RefKind::Value),
        "tuple_struct_pattern" | "struct_pattern" => {
            if let Some(ty) = node.child_by_field_name("type") {
                match ty.kind() {
                    "scoped_identifier" | "scoped_type_identifier" => {
                        handle_scoped_ident(ty, src, out, scope, RefKind::Type);
                    }
                    _ => walk_path_prefix(ty, src, out, scope),
                }
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if Some(child) != node.child_by_field_name("type") {
                    bind_pattern(child, src, out, scope);
                }
            }
        }
        "field_pattern" => {
            if let Some(pat) = node.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            } else if let Some(name) = node.child_by_field_name("name") {
                scope.bind(node_text(name, src));
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                bind_pattern(child, src, out, scope);
            }
        }
    }
}

pub(super) fn bind_type_params(tp: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = tp.walk();
    for child in tp.children(&mut cursor) {
        match child.kind() {
            "type_identifier" => scope.bind(node_text(child, src)),
            "type_parameter" => {
                if let Some(name) = child.child_by_field_name("name") {
                    scope.bind(node_text(name, src));
                }
                if let Some(bounds) = child.child_by_field_name("bounds") {
                    walk(bounds, src, out, scope, false);
                }
                if let Some(def_ty) = child.child_by_field_name("default_type") {
                    walk(def_ty, src, out, scope, false);
                }
            }
            "const_parameter" => {
                if let Some(name) = child.child_by_field_name("name") {
                    scope.bind(node_text(name, src));
                }
                if let Some(ty) = child.child_by_field_name("type") {
                    walk(ty, src, out, scope, false);
                }
            }
            _ => {}
        }
    }
}

pub(super) fn walk_where_clause(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "where_clause" {
            walk(child, src, out, scope, false);
        }
    }
}
