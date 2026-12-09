//! TypeScript / TSX 语法树提取器：类字段、变量与解构声明、调用、JSX、成员访问、导入与参数绑定。

use super::{SKIP_IDENTS, walk};
use crate::model::{DefKind, RefForm, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text};
use tree_sitter::Node;

/// 从模块路径字面量（如 `"./utils.js"`、`"../foo/index.ts"`）抽取出模块名，供通配导入/再导出建立引用。
pub(super) fn module_specifier_stem(node: Node, src: &str) -> Option<String> {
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

pub(super) fn handle_class_field(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let name = node.child_by_field_name("name");
    let ty = node.child_by_field_name("type");
    let val = node.child_by_field_name("value");

    // 遍历前置装饰器并找到字段声明本身的签名起点（跳过装饰器行，避免多行装饰器截断签名）。
    let mut sig_start = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "decorator" {
            walk(child, src, out, scope, None);
        } else if sig_start.is_none() {
            sig_start = Some(child.start_byte());
        }
    }
    let start = sig_start.unwrap_or_else(|| node.start_byte());

    if let Some(n) = name {
        if matches!(
            n.kind(),
            "property_identifier" | "private_property_identifier"
        ) {
            let (kind, sig) = match val {
                Some(v) if matches!(v.kind(), "arrow_function" | "function_expression") => {
                    let body = v.child_by_field_name("body");
                    (
                        DefKind::Method,
                        header_sig(src, start, node.end_byte(), body),
                    )
                }
                _ => {
                    let readonly = has_modifier_before(node, n, "readonly");
                    let k = if readonly {
                        DefKind::Const
                    } else {
                        DefKind::Var
                    };
                    (k, line_sig(src, start, node.end_byte()))
                }
            };
            out.add_def(node_text(n, src), kind, line_of(n), sig);
        } else if n.kind() == "computed_property_name" {
            walk(n, src, out, scope, None);
        }
    }
    if let Some(t) = ty {
        walk(t, src, out, scope, None);
    }
    if let Some(v) = val {
        walk(v, src, out, scope, None);
    }
}

/// 检查 `node` 在 `before` 节点之前的直接子节点里是否存在指定修饰符（如 `readonly`）。
fn has_modifier_before(node: Node, before: Node, modifier_kind: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.id() == before.id() {
            break;
        }
        if child.kind() == modifier_kind {
            return true;
        }
    }
    false
}

pub(super) fn walk_heritage(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

pub(super) fn handle_var_decl(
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
                        let body = v.child_by_field_name("body");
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

/// 顶层解构声明（如 `export const { a, [KEY]: c = fallback() } = obj`）抽出绑定的定义并遍历计算键与默认值表达式。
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
            if let Some(key) = node.child_by_field_name("key")
                && key.kind() == "computed_property_name"
            {
                walk(key, src, out, scope, None);
            }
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

pub(super) fn handle_call_or_new(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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
                    out.add_ref_full(
                        name,
                        RefKind::Call,
                        line_of(func),
                        Some(RefForm::Free),
                        None,
                    );
                }
            }
            "member_expression" => {
                let mut form = RefForm::Member;
                if let Some(obj) = func.child_by_field_name("object") {
                    let obj_text = node_text(obj, src).trim();
                    if obj_text == "this" || obj_text == "super" {
                        form = RefForm::Method;
                    }
                    walk(obj, src, out, scope, None);
                }
                if let Some(prop) = func.child_by_field_name("property") {
                    out.add_ref_full(
                        node_text(prop, src),
                        RefKind::Call,
                        line_of(prop),
                        Some(form),
                        None,
                    );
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

pub(super) fn handle_jsx(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(name) = node.child_by_field_name("name") {
        let text = node_text(name, src);
        // 大写开头的是组件（如 `<MyButton />`），小写是 HTML 标签。
        if name.kind() == "identifier" && text.chars().next().is_some_and(char::is_uppercase) {
            out.add_ref_full(
                text,
                RefKind::Call,
                line_of(name),
                Some(RefForm::Free),
                None,
            );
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

pub(super) fn handle_member(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(obj) = node.child_by_field_name("object") {
        let is_instance = is_instance_expr(obj, src, scope);
        walk(obj, src, out, scope, None);
        if !is_instance && let Some(prop) = node.child_by_field_name("property") {
            out.add_ref(node_text(prop, src), RefKind::Value, line_of(prop));
        }
    }
}

fn is_instance_expr(node: Node, src: &str, scope: &Scope) -> bool {
    match node.kind() {
        "this" | "super" => true,
        "identifier" => {
            let text = node_text(node, src);
            text == "this" || scope.is_local(text)
        }
        "member_expression" => node
            .child_by_field_name("object")
            .is_some_and(|obj| is_instance_expr(obj, src, scope)),
        "call_expression" | "subscript_expression" | "parenthesized_expression" => true,
        _ => false,
    }
}

pub(super) fn handle_import(node: Node, src: &str, out: &mut Collector) {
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

pub(super) fn walk_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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

pub(super) fn bind_pattern(node: Node, src: &str, scope: &mut Scope) {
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

pub(super) fn bind_type_params(tp: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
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
