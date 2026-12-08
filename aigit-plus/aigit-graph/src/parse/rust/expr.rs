//! Rust 语法树提取器：调用、宏与 token 树、路径、导入、形参、模式与泛型绑定。

use super::{SKIP_IDENTS, walk};
use crate::model::RefKind;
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
                out.add_ref(name, RefKind::Call, line_of(node));
            }
        }
        "field_expression" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            if let Some(field) = node.child_by_field_name("field") {
                out.add_ref(node_text(field, src), RefKind::Call, line_of(field));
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
            "identifier" => out.add_ref(node_text(m, src), RefKind::Call, line_of(m)),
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

pub(super) fn walk_token_tree(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "line_comment"
            | "block_comment"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "byte_string_literal"
            | "byte_literal" => {}
            "token_tree" | "token_repetition" => walk_token_tree(child, src, out, scope),
            "identifier" => {
                let name = node_text(child, src);
                if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                    out.add_ref(name, RefKind::Value, line_of(child));
                }
            }
            _ => {}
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
    if let Some(path) = node.child_by_field_name("path") {
        walk_path_prefix(path, src, out, scope);
    }
    if let Some(name) = node.child_by_field_name("name") {
        let text = node_text(name, src);
        if !SKIP_IDENTS.contains(&text) {
            out.add_ref(text, leaf_kind, line_of(name));
        }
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
    match node.kind() {
        "identifier" => {
            let text = node_text(node, src);
            if !SKIP_IDENTS.contains(&text) {
                out.add_ref(text, RefKind::Import, line_of(node));
            }
        }
        "use_as_clause" => {
            if let Some(path) = node.child_by_field_name("path") {
                walk_use(path, src, out);
            }
        }
        "scoped_identifier" | "scoped_use_list" | "use_wildcard" | "use_list" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_use(child, src, out);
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
                walk_path_prefix(ty, src, out, scope);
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
