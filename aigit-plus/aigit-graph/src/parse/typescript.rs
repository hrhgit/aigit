//! TypeScript / TSX 语法树提取器：定义、签名、调用、类型、导入和值引用。

use crate::model::{DefKind, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text};
use tree_sitter::Node;

const SKIP_IDENTS: &[&str] = &["this", "super", "undefined", "null", "true", "false"];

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

/// 从模块路径字面量（如 `"./utils.js"`、`"../foo/index.ts"`）抽取出模块名，供通配导入/再导出建立引用。
fn module_specifier_stem(node: Node, src: &str) -> Option<String> {
    let raw = node_text(node, src).trim();
    let unquoted = raw
        .strip_prefix(['"', '\''])
        .and_then(|s| s.strip_suffix(['"', '\'']))
        .unwrap_or(raw);
    let mut segs: Vec<&str> = unquoted
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    let last = segs.pop()?;
    let stem = strip_js_ext(last);
    let picked = if stem == "index" {
        segs.pop().map(strip_js_ext).unwrap_or(stem)
    } else {
        stem
    };
    (!picked.is_empty()).then(|| picked.to_string())
}

fn strip_js_ext(name: &str) -> &str {
    for ext in [
        ".d.ts", ".mts", ".cts", ".tsx", ".ts", ".mjs", ".cjs", ".jsx", ".js",
    ] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem;
        }
    }
    name
}

fn walk(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, sig_start: Option<usize>) {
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

fn handle_class_field(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let name = node.child_by_field_name("name");
    let ty = node.child_by_field_name("type");
    let val = node.child_by_field_name("value");
    if let Some(n) = name
        && matches!(
            n.kind(),
            "property_identifier" | "private_property_identifier"
        )
    {
        let (kind, sig) = match val {
            Some(v) if matches!(v.kind(), "arrow_function" | "function_expression") => {
                let body = v
                    .child_by_field_name("body")
                    .filter(|b| b.kind() == "statement_block");
                (
                    DefKind::Method,
                    header_sig(src, node.start_byte(), node.end_byte(), body),
                )
            }
            _ => {
                let readonly = node_text(node, src)
                    .split_whitespace()
                    .take_while(|tok| *tok != node_text(n, src))
                    .any(|tok| tok == "readonly");
                let k = if readonly {
                    DefKind::Const
                } else {
                    DefKind::Var
                };
                (k, line_sig(src, node.start_byte(), node.end_byte()))
            }
        };
        out.add_def(node_text(n, src), kind, line_of(n), sig);
    }
    if let Some(t) = ty {
        walk(t, src, out, scope, None);
    }
    if let Some(v) = val {
        walk(v, src, out, scope, None);
    }
}

fn walk_heritage(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "identifier" | "type_identifier" => {
                let name = node_text(child, src);
                if !scope.is_local(name) {
                    out.add_ref(name, RefKind::Type, line_of(child));
                }
            }
            _ => walk_heritage(child, src, out, scope),
        }
    }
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

fn handle_var_decl(
    node: Node,
    sig_start: usize,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
    top_level: bool,
) {
    let is_const = node_text(node, src).trim_start().starts_with("const");
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "variable_declarator" {
            continue;
        }
        let name = child.child_by_field_name("name");
        let ty = child.child_by_field_name("type");
        let val = child.child_by_field_name("value");
        if top_level && let Some(n) = name {
            if n.kind() == "identifier" {
                let (kind, sig) = match val {
                    Some(v) if matches!(v.kind(), "arrow_function" | "function_expression") => {
                        let body = v
                            .child_by_field_name("body")
                            .filter(|b| b.kind() == "statement_block");
                        (
                            DefKind::Fn,
                            header_sig(src, sig_start, child.end_byte(), body),
                        )
                    }
                    _ => {
                        let k = if is_const {
                            DefKind::Const
                        } else {
                            DefKind::Var
                        };
                        (k, line_sig(src, sig_start, child.end_byte()))
                    }
                };
                out.add_def(node_text(n, src), kind, line_of(n), sig);
            } else {
                let kind = if is_const {
                    DefKind::Const
                } else {
                    DefKind::Var
                };
                let sig = line_sig(src, sig_start, child.end_byte());
                collect_pattern_defs(n, &sig, kind, src, out, scope);
            }
        }
        if let Some(t) = ty {
            walk(t, src, out, scope, None);
        }
        if let Some(v) = val {
            walk(v, src, out, scope, None);
        }
        if !top_level && let Some(n) = name {
            bind_pattern(n, src, scope);
        }
    }
}

/// 顶层解构声明（如 `export const { a, b: c = fallback() } = obj`）抽出绑定的定义并遍历默认值表达式。
fn collect_pattern_defs(
    node: Node,
    sig: &str,
    kind: DefKind,
    src: &str,
    out: &mut Collector,
    scope: &mut Scope,
) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            out.add_def(node_text(node, src), kind, line_of(node), sig.to_string());
        }
        "pair_pattern" => {
            if let Some(val) = node.child_by_field_name("value") {
                collect_pattern_defs(val, sig, kind, src, out, scope);
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_pattern_defs(left, sig, kind, src, out, scope);
            }
            if let Some(right) = node.child_by_field_name("right") {
                walk(right, src, out, scope, None);
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_pattern_defs(child, sig, kind, src, out, scope);
            }
        }
    }
}

fn handle_call_or_new(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let target_field = if node.kind() == "new_expression" {
        "constructor"
    } else {
        "function"
    };
    if let Some(func) = node.child_by_field_name(target_field) {
        match func.kind() {
            "identifier" => {
                let name = node_text(func, src);
                if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                    out.add_ref(name, RefKind::Call, line_of(func));
                }
            }
            "member_expression" => {
                if let Some(obj) = func.child_by_field_name("object") {
                    walk(obj, src, out, scope, None);
                }
                if let Some(prop) = func.child_by_field_name("property") {
                    out.add_ref(node_text(prop, src), RefKind::Call, line_of(prop));
                }
            }
            _ => walk(func, src, out, scope, None),
        }
    }
    if let Some(ta) = node.child_by_field_name("type_arguments") {
        walk(ta, src, out, scope, None);
    }
    if let Some(args) = node.child_by_field_name("arguments") {
        walk(args, src, out, scope, None);
    }
}

fn handle_jsx(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(name) = node.child_by_field_name("name") {
        let text = node_text(name, src);
        // 大写开头的是组件（如 `<MyButton />`），小写是 HTML 标签。
        if name.kind() == "identifier" && text.chars().next().is_some_and(char::is_uppercase) {
            out.add_ref(text, RefKind::Call, line_of(name));
        } else if name.kind() == "member_expression" {
            handle_member(name, src, out, scope);
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child) != node.child_by_field_name("name") {
            walk(child, src, out, scope, None);
        }
    }
}

fn handle_member(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(obj) = node.child_by_field_name("object") {
        let obj_text = node_text(obj, src);
        let is_this_or_local = obj_text == "this" || scope.is_local(obj_text);
        walk(obj, src, out, scope, None);
        if !is_this_or_local && let Some(prop) = node.child_by_field_name("property") {
            out.add_ref(node_text(prop, src), RefKind::Value, line_of(prop));
        }
    }
}

fn handle_import(node: Node, src: &str, out: &mut Collector) {
    let source = node.child_by_field_name("source");
    let mut has_clause = false;
    let mut has_namespace = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "import_clause" {
            has_clause = true;
            if walk_import_clause(child, src, out) {
                has_namespace = true;
            }
        }
    }
    // `import * as ns from "./m"` 或副作用 `import "./m"` 补记模块名引用。
    if (!has_clause || has_namespace)
        && let Some(src_node) = source
        && let Some(stem) = module_specifier_stem(src_node, src)
    {
        out.add_ref(&stem, RefKind::Import, line_of(src_node));
    }
}

fn walk_import_clause(node: Node, src: &str, out: &mut Collector) -> bool {
    let mut has_namespace = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "identifier" => out.add_ref(node_text(child, src), RefKind::Import, line_of(child)),
            "import_specifier" => {
                if let Some(name) = child.child_by_field_name("name") {
                    out.add_ref(node_text(name, src), RefKind::Import, line_of(name));
                }
            }
            "namespace_import" => {
                has_namespace = true;
                let mut nc = child.walk();
                for sub in child.children(&mut nc) {
                    if sub.kind() == "identifier" {
                        out.add_ref(node_text(sub, src), RefKind::Import, line_of(sub));
                    }
                }
            }
            "named_imports" if walk_import_clause(child, src, out) => {
                has_namespace = true;
            }
            _ => {}
        }
    }
    has_namespace
}

fn walk_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if matches!(child.kind(), "required_parameter" | "optional_parameter") {
            if let Some(ty) = child.child_by_field_name("type") {
                walk(ty, src, out, scope, None);
            }
            if let Some(val) = child.child_by_field_name("value") {
                walk(val, src, out, scope, None);
            }
            if let Some(pat) = child.child_by_field_name("pattern") {
                bind_pattern(pat, src, scope);
            }
        }
    }
}

fn bind_pattern(node: Node, src: &str, scope: &mut Scope) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => scope.bind(node_text(node, src)),
        "pair_pattern" => {
            if let Some(val) = node.child_by_field_name("value") {
                bind_pattern(val, src, scope);
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                bind_pattern(child, src, scope);
            }
        }
    }
}

fn bind_type_params(tp: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = tp.walk();
    for child in tp.children(&mut cursor) {
        if child.kind() == "type_parameter" {
            if let Some(name) = child.child_by_field_name("name") {
                scope.bind(node_text(name, src));
            }
            if let Some(constraint) = child.child_by_field_name("constraint") {
                walk(constraint, src, out, scope, None);
            }
            if let Some(default) = child.child_by_field_name("value") {
                walk(default, src, out, scope, None);
            }
        }
    }
}
