//! TypeScript / TSX 语法树提取器：顶层分发、导出与类型/函数/类/模块声明。

mod members;

use crate::model::{DefKind, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text};
use members::{
    bind_pattern, bind_type_params, handle_call_or_new, handle_class_field, handle_import,
    handle_jsx, handle_member, handle_var_decl, module_specifier_stem, walk_heritage, walk_params,
};
use tree_sitter::Node;

pub(super) const SKIP_IDENTS: &[&str] = &["this", "super", "undefined", "null", "true", "false"];

pub(crate) fn extract(root: Node, src: &str, out: &mut Collector) {
    let mut scope = Scope::default();
    walk_top_level(root, src, out, &mut scope);
}

fn walk_top_level(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "export_statement" => handle_export(child, src, out, scope),
            "lexical_declaration" | "variable_declaration" => {
                handle_var_decl(child, child.start_byte(), src, out, scope, true);
            }
            _ => walk(child, src, out, scope, None),
        }
    }
}

fn handle_export(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    // Re-export: `export { Foo, bar as b } from "./mod"` / `export * from "./mod"` / `export * as ns from "./mod"`
    if let Some(source) = node.child_by_field_name("source") {
        let had_spec = walk_export_clause(node, src, out);
        if !had_spec && let Some(stem) = module_specifier_stem(source, src) {
            out.add_ref(&stem, RefKind::Import, line_of(source));
        }
        return;
    }
    let prefix_start = node.start_byte();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "lexical_declaration" | "variable_declaration" => {
                handle_var_decl(child, prefix_start, src, out, scope, true);
            }
            "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "module"
            | "internal_module" => {
                walk(child, src, out, scope, Some(prefix_start));
            }
            _ => walk(child, src, out, scope, None),
        }
    }
}

fn walk_export_clause(node: Node, src: &str, out: &mut Collector) -> bool {
    let mut had_spec = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "export_specifier" => {
                if let Some(name) = child.child_by_field_name("name") {
                    out.add_ref(node_text(name, src), RefKind::Import, line_of(name));
                    had_spec = true;
                }
            }
            "namespace_export" => {
                let mut nc = child.walk();
                for sub in child.children(&mut nc) {
                    if sub.kind() == "identifier" {
                        out.add_ref(node_text(sub, src), RefKind::Import, line_of(sub));
                    }
                }
            }
            _ => {
                if walk_export_clause(child, src, out) {
                    had_spec = true;
                }
            }
        }
    }
    had_spec
}

pub(super) fn walk(
    node: Node,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    sig_start: Option<usize>,
) {
    match node.kind() {
        "comment" | "string" | "string_fragment" | "regex" | "predefined_type" => return,
        "import_statement" => return handle_import(node, src, out),
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            return handle_fn(node, sig_start, src, out, scope, DefKind::Fn);
        }
        "method_definition" | "method_signature" | "abstract_method_signature" => {
            return handle_fn(node, sig_start, src, out, scope, DefKind::Method);
        }
        "public_field_definition" | "field_definition" => {
            return handle_class_field(node, src, out, scope);
        }
        "class_declaration" | "abstract_class_declaration" => {
            return handle_class(node, sig_start, src, out, scope);
        }
        "interface_declaration" => return handle_interface(node, sig_start, src, out, scope),
        "type_alias_declaration" => return handle_type_alias(node, sig_start, src, out, scope),
        "enum_declaration" => return handle_enum(node, sig_start, src, out, scope),
        "module" | "internal_module" => return handle_module(node, sig_start, src, out, scope),
        "lexical_declaration" | "variable_declaration" => {
            return handle_var_decl(node, node.start_byte(), src, out, scope, false);
        }
        "arrow_function" | "function_expression" => {
            return handle_fn_expr(node, src, out, scope);
        }
        "call_expression" | "new_expression" => return handle_call_or_new(node, src, out, scope),
        "jsx_opening_element" | "jsx_self_closing_element" => {
            return handle_jsx(node, src, out, scope);
        }
        "jsx_closing_element" => return,
        "type_identifier" => {
            let name = node_text(node, src);
            if !scope.is_local(name) {
                out.add_ref(name, RefKind::Type, line_of(node));
            }
            return;
        }
        "member_expression" => return handle_member(node, src, out, scope),
        "pair" => {
            if let Some(key) = node.child_by_field_name("key")
                && key.kind() == "computed_property_name"
            {
                walk(key, src, out, scope, None);
            }
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, None);
            }
            return;
        }
        "shorthand_property_identifier" => {
            let name = node_text(node, src);
            if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                out.add_ref(name, RefKind::Value, line_of(node));
            }
            return;
        }
        "catch_clause" => {
            scope.push();
            if let Some(param) = node.child_by_field_name("parameter") {
                bind_pattern(param, src, scope);
            }
            if let Some(ty) = node.child_by_field_name("type") {
                walk(ty, src, out, scope, None);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk_children(body, src, out, scope);
            }
            scope.pop();
            return;
        }
        "for_statement" => {
            scope.push();
            walk_children(node, src, out, scope);
            scope.pop();
            return;
        }
        "for_in_statement" => {
            scope.push();
            if let Some(right) = node.child_by_field_name("right") {
                walk(right, src, out, scope, None);
            }
            if let Some(left) = node.child_by_field_name("left") {
                bind_pattern(left, src, scope);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope, None);
            }
            scope.pop();
            return;
        }
        "statement_block" => {
            scope.push();
            walk_children(node, src, out, scope);
            scope.pop();
            return;
        }
        "identifier" => {
            let name = node_text(node, src);
            if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                out.add_ref(name, RefKind::Value, line_of(node));
            }
            return;
        }
        _ => {}
    }
    walk_children(node, src, out, scope);
}

fn walk_children(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, src, out, scope, None);
    }
}

fn handle_fn(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    kind: DefKind,
) {
    let body = node.child_by_field_name("body");
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = header_sig(src, start, node.end_byte(), body);
        out.add_def(node_text(name, src), kind, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(params) = node.child_by_field_name("parameters") {
        walk_params(params, src, out, scope);
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        walk(ret, src, out, scope, None);
    }
    if let Some(b) = body {
        walk_children(b, src, out, scope);
    }
    scope.pop();
}

fn handle_fn_expr(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(p) = node.child_by_field_name("parameter") {
        scope.bind(node_text(p, src));
    }
    if let Some(params) = node.child_by_field_name("parameters") {
        walk_params(params, src, out, scope);
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        walk(ret, src, out, scope, None);
    }
    if let Some(b) = node.child_by_field_name("body") {
        walk(b, src, out, scope, None);
    }
    scope.pop();
}

fn handle_class(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    let body = node.child_by_field_name("body");
    let class_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_string());
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = header_sig(src, start, node.end_byte(), body);
        out.add_def(node_text(name, src), DefKind::Class, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "class_heritage" {
            walk_heritage(child, src, out, scope);
        }
    }
    if let Some(b) = body {
        if let Some(c) = class_name {
            out.push_container(format!("class {c}"));
            walk_children(b, src, out, scope);
            out.pop_container();
        } else {
            walk_children(b, src, out, scope);
        }
    }
    scope.pop();
}

fn handle_interface(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    let body = node.child_by_field_name("body");
    let iface_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_string());
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = header_sig(src, start, node.end_byte(), body);
        out.add_def(node_text(name, src), DefKind::Interface, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "extends_type_clause" {
            walk_heritage(child, src, out, scope);
        }
    }
    if let Some(b) = body {
        if let Some(i) = iface_name {
            out.push_container(format!("interface {i}"));
            walk_children(b, src, out, scope);
            out.pop_container();
        } else {
            walk_children(b, src, out, scope);
        }
    }
    scope.pop();
}

fn handle_type_alias(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = line_sig(src, start, node.end_byte());
        out.add_def(node_text(name, src), DefKind::Type, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(val) = node.child_by_field_name("value") {
        walk(val, src, out, scope, None);
    }
    scope.pop();
}

fn handle_enum(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    let body = node.child_by_field_name("body");
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = header_sig(src, start, node.end_byte(), body);
        out.add_def(node_text(name, src), DefKind::Enum, line_of(name), sig);
    }
    if let Some(b) = body {
        walk_children(b, src, out, scope);
    }
}

fn handle_module(
    node: Node,
    sig_start: Option<usize>,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    let body = node.child_by_field_name("body");
    let mod_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_string());
    if let Some(name) = node.child_by_field_name("name") {
        let start = sig_start.unwrap_or_else(|| node.start_byte());
        let sig = header_sig(src, start, node.end_byte(), body);
        out.add_def(node_text(name, src), DefKind::Mod, line_of(name), sig);
    }
    if let Some(b) = body {
        if let Some(m) = mod_name {
            out.push_container(format!("namespace {m}"));
            walk_top_level(b, src, out, scope);
            out.pop_container();
        } else {
            walk_top_level(b, src, out, scope);
        }
    }
}
