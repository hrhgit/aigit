//! Rust 语法树提取器：定义、签名、调用、类型、导入和值引用。

use crate::model::{DefKind, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text, normalize_sig};
use tree_sitter::Node;

const SKIP_IDENTS: &[&str] = &[
    "self", "Self", "super", "crate", "true", "false", "as", "async", "await", "break", "const",
    "continue", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "trait", "type",
    "unsafe", "use", "where", "while",
];

pub(crate) fn extract(root: Node, src: &str, out: &mut Collector) {
    let mut scope = Scope::default();
    walk(root, src, out, &mut scope, false);
}

fn walk(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, in_type_body: bool) {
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
    let trait_name = if node.kind() == "trait_item" {
        node.child_by_field_name("name")
            .map(|n| format!("trait {}", node_text(n, src)))
    } else {
        None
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
        if let Some(c) = trait_name {
            out.push_container(c);
            walk(b, src, out, scope, true);
            out.pop_container();
        } else {
            walk(b, src, out, scope, false);
        }
    }
    scope.pop();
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

fn handle_call(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn handle_macro_call(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn walk_token_tree(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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
            "token_tree" => walk_token_tree(child, src, out, scope),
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

fn handle_scoped_ident(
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

fn walk_use(node: Node, src: &str, out: &mut Collector) {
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

fn walk_fn_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn bind_closure_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn bind_pattern(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn bind_type_params(tp: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

fn walk_where_clause(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "where_clause" {
            walk(child, src, out, scope, false);
        }
    }
}
