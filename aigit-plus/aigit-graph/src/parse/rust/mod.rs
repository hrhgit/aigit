//! Rust 语法树提取器：顶层分发与各类定义（函数、结构体、枚举、trait、类型、常量、模块、宏、impl）。

mod expr;
#[cfg(test)]
mod tests;

use crate::model::{DefKind, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text, normalize_sig};
use expr::{
    bind_closure_params, bind_pattern, bind_type_params, handle_call, handle_macro_call,
    handle_scoped_ident, walk_fn_params, walk_token_tree, walk_use, walk_where_clause,
};
use tree_sitter::Node;

pub(super) const SKIP_IDENTS: &[&str] = &[
    "self", "Self", "super", "crate", "true", "false", "as", "async", "await", "break", "const",
    "continue", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "trait", "type",
    "unsafe", "use", "where", "while",
];

pub(crate) fn extract(root: Node, src: &str, out: &mut Collector) {
    let mut scope = Scope::default();
    walk(root, src, out, &mut scope, false);
}

pub(super) fn walk(
    node: Node,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    in_type_body: bool,
) {
    match node.kind() {
        "line_comment"
        | "block_comment"
        | "string_literal"
        | "raw_string_literal"
        | "char_literal"
        | "byte_string_literal"
        | "byte_literal"
        | "primitive_type"
        | "lifetime" => return,

        "function_item" | "function_signature_item" => {
            return handle_fn(node, src, out, scope, in_type_body);
        }
        "struct_item" => return handle_struct(node, src, out, scope),
        "enum_item" | "union_item" | "trait_item" => {
            return handle_type_item(node, src, out, scope);
        }
        "type_item" => return handle_type_alias(node, src, out, scope),
        "const_item" | "static_item" => return handle_const_static(node, src, out, scope),
        "mod_item" => return handle_mod(node, src, out, scope),
        "macro_definition" => return handle_macro_def(node, src, out, scope),
        "impl_item" => return handle_impl(node, src, out, scope),

        "use_declaration" => {
            if let Some(arg) = node.child_by_field_name("argument") {
                walk_use(arg, src, out);
            }
            return;
        }
        "call_expression" => return handle_call(node, src, out, scope),
        "macro_invocation" => return handle_macro_call(node, src, out, scope),
        "scoped_identifier" => return handle_scoped_ident(node, src, out, scope, RefKind::Value),
        "scoped_type_identifier" => {
            return handle_scoped_ident(node, src, out, scope, RefKind::Type);
        }
        "enum_variant" => return handle_enum_variant(node, src, out, scope),
        "type_identifier" => {
            let name = node_text(node, src);
            if !scope.is_local(name) {
                out.add_ref(name, RefKind::Type, line_of(node));
            }
            return;
        }
        "field_expression" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            return;
        }
        "field_declaration" => {
            if let Some(ty) = node.child_by_field_name("type") {
                walk(ty, src, out, scope, false);
            }
            return;
        }
        "field_initializer" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            return;
        }
        "shorthand_field_initializer" => return,
        "let_declaration" => {
            if let Some(ty) = node.child_by_field_name("type") {
                walk(ty, src, out, scope, false);
            }
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            if let Some(alt) = node.child_by_field_name("alternative") {
                walk(alt, src, out, scope, false);
            }
            if let Some(pat) = node.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            }
            return;
        }
        "let_condition" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            if let Some(pat) = node.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            }
            return;
        }
        "if_expression" | "while_expression" => {
            scope.push();
            if let Some(cond) = node.child_by_field_name("condition") {
                walk(cond, src, out, scope, false);
            }
            if let Some(cons) = node.child_by_field_name("consequence") {
                walk(cons, src, out, scope, false);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope, false);
            }
            scope.pop();
            if let Some(alt) = node.child_by_field_name("alternative") {
                walk(alt, src, out, scope, false);
            }
            return;
        }
        "for_expression" => {
            scope.push();
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            if let Some(pat) = node.child_by_field_name("pattern") {
                bind_pattern(pat, src, out, scope);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope, false);
            }
            scope.pop();
            return;
        }
        "match_arm" => {
            scope.push();
            if let Some(pat) = node.child_by_field_name("pattern") {
                if pat.kind() == "match_pattern" {
                    // tree-sitter-rust 把 `if <guard>` 放在 match_pattern 的 condition 字段里：
                    // 先绑定模式变量，再按表达式遍历 guard，避免把 guard 里调用的函数/常量误绑成局部变量。
                    let cond = pat.child_by_field_name("condition");
                    let mut cursor = pat.walk();
                    for child in pat.children(&mut cursor) {
                        if Some(child) != cond {
                            bind_pattern(child, src, out, scope);
                        }
                    }
                    if let Some(c) = cond {
                        walk(c, src, out, scope, false);
                    }
                } else {
                    bind_pattern(pat, src, out, scope);
                }
            }
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope, false);
            }
            scope.pop();
            return;
        }
        "closure_expression" => {
            scope.push();
            if let Some(params) = node.child_by_field_name("parameters") {
                bind_closure_params(params, src, out, scope);
            }
            if let Some(ret) = node.child_by_field_name("return_type") {
                walk(ret, src, out, scope, false);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope, false);
            }
            scope.pop();
            return;
        }
        "block" => {
            scope.push();
            walk_children(node, src, out, scope, false);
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
    walk_children(node, src, out, scope, in_type_body);
}

fn walk_children(
    node: Node,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    in_type_body: bool,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, src, out, scope, in_type_body);
    }
}

fn handle_fn(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, is_method: bool) {
    let body = node.child_by_field_name("body");
    if let Some(name) = node.child_by_field_name("name") {
        let kind = if is_method {
            DefKind::Method
        } else {
            DefKind::Fn
        };
        let sig = header_sig(src, node.start_byte(), node.end_byte(), body);
        out.add_def(node_text(name, src), kind, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(params) = node.child_by_field_name("parameters") {
        walk_fn_params(params, src, out, scope);
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        walk(ret, src, out, scope, false);
    }
    walk_where_clause(node, src, out, scope);
    if let Some(b) = body {
        walk_children(b, src, out, scope, false);
    }
    scope.pop();
}

fn handle_struct(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let body = node.child_by_field_name("body");
    // 元组结构体保留括号字段在签名里，花括号结构体截到 `{` 之前。
    let cut = body.filter(|b| b.kind() == "field_declaration_list");
    if let Some(name) = node.child_by_field_name("name") {
        let sig = header_sig(src, node.start_byte(), node.end_byte(), cut);
        out.add_def(node_text(name, src), DefKind::Struct, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    walk_where_clause(node, src, out, scope);
    if let Some(b) = body {
        walk(b, src, out, scope, false);
    }
    scope.pop();
}

fn handle_type_item(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let body = node.child_by_field_name("body");
    let kind = match node.kind() {
        "enum_item" => DefKind::Enum,
        "union_item" => DefKind::Union,
        _ => DefKind::Trait,
    };
    let container = match node.kind() {
        "trait_item" => node
            .child_by_field_name("name")
            .map(|n| format!("trait {}", node_text(n, src))),
        "enum_item" => node
            .child_by_field_name("name")
            .map(|n| format!("enum {}", node_text(n, src))),
        _ => None,
    };
    if let Some(name) = node.child_by_field_name("name") {
        let sig = header_sig(src, node.start_byte(), node.end_byte(), body);
        out.add_def(node_text(name, src), kind, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(bounds) = node.child_by_field_name("bounds") {
        walk(bounds, src, out, scope, false);
    }
    walk_where_clause(node, src, out, scope);
    if let Some(b) = body {
        let in_trait = node.kind() == "trait_item";
        if let Some(c) = container {
            out.push_container(c);
            walk(b, src, out, scope, in_trait);
            out.pop_container();
        } else {
            walk(b, src, out, scope, false);
        }
    }
    scope.pop();
}

fn handle_enum_variant(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(name) = node.child_by_field_name("name") {
        let sig = normalize_sig(node_text(node, src));
        out.add_def(node_text(name, src), DefKind::Variant, line_of(name), sig);
    }
    if let Some(body) = node.child_by_field_name("body") {
        walk(body, src, out, scope, false);
    }
    if let Some(val) = node.child_by_field_name("value") {
        walk(val, src, out, scope, false);
    }
}

fn handle_type_alias(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(name) = node.child_by_field_name("name") {
        let sig = line_sig(src, node.start_byte(), node.end_byte());
        out.add_def(node_text(name, src), DefKind::Type, line_of(name), sig);
    }
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(ty) = node.child_by_field_name("type") {
        walk(ty, src, out, scope, false);
    }
    scope.pop();
}

fn handle_const_static(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let kind = if node.kind() == "const_item" {
        DefKind::Const
    } else {
        DefKind::Static
    };
    if let Some(name) = node.child_by_field_name("name") {
        let sig = line_sig(src, node.start_byte(), node.end_byte());
        out.add_def(node_text(name, src), kind, line_of(name), sig);
    }
    if let Some(ty) = node.child_by_field_name("type") {
        walk(ty, src, out, scope, false);
    }
    if let Some(val) = node.child_by_field_name("value") {
        walk(val, src, out, scope, false);
    }
}

fn handle_mod(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let body = node.child_by_field_name("body");
    let mod_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_string());
    if let Some(name) = node.child_by_field_name("name") {
        let sig = header_sig(src, node.start_byte(), node.end_byte(), body);
        out.add_def(node_text(name, src), DefKind::Mod, line_of(name), sig);
    }
    if let Some(b) = body {
        if let Some(m) = mod_name {
            out.push_container(format!("mod {m}"));
            walk(b, src, out, scope, false);
            out.pop_container();
        } else {
            walk(b, src, out, scope, false);
        }
    }
}

fn handle_macro_def(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(name) = node.child_by_field_name("name") {
        let sig = line_sig(src, node.start_byte(), node.end_byte());
        out.add_def(node_text(name, src), DefKind::Macro, line_of(name), sig);
    }
    // 遍历每条 macro_rule 的展开体（right），跳过匹配模式（left）以免把 `$x:expr` 的片段类型当成引用。
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "macro_rule"
            && let Some(right) = child.child_by_field_name("right")
        {
            walk_token_tree(right, src, out, scope);
        }
    }
}

fn handle_impl(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let container = node.child_by_field_name("type").map(|ty| {
        let ty_s = normalize_sig(node_text(ty, src));
        match node.child_by_field_name("trait") {
            Some(tr) => format!("impl {} for {ty_s}", normalize_sig(node_text(tr, src))),
            None => format!("impl {ty_s}"),
        }
    });
    scope.push();
    if let Some(tp) = node.child_by_field_name("type_parameters") {
        bind_type_params(tp, src, out, scope);
    }
    if let Some(tr) = node.child_by_field_name("trait") {
        walk(tr, src, out, scope, false);
    }
    if let Some(ty) = node.child_by_field_name("type") {
        walk(ty, src, out, scope, false);
    }
    walk_where_clause(node, src, out, scope);
    if let Some(body) = node.child_by_field_name("body") {
        if let Some(c) = container {
            out.push_container(c);
            walk(body, src, out, scope, true);
            out.pop_container();
        } else {
            walk(body, src, out, scope, true);
        }
    }
    scope.pop();
}
