//! Python 语法树提取器：定义、签名、调用、类型标注、导入和值引用。

use crate::model::{DefKind, RefForm, RefKind};
use crate::parse::{Collector, Scope, header_sig, line_of, line_sig, node_text};
use tree_sitter::Node;

const SKIP_IDENTS: &[&str] = &["self", "cls", "None", "True", "False", "super"];

const BUILTIN_TYPES: &[&str] = &[
    "int",
    "str",
    "float",
    "bool",
    "bytes",
    "None",
    "list",
    "dict",
    "set",
    "tuple",
    "frozenset",
    "object",
    "type",
    "Any",
    "Optional",
    "Union",
    "Callable",
    "Iterable",
    "Iterator",
    "Sequence",
    "Mapping",
    "List",
    "Dict",
    "Set",
    "Tuple",
];

pub(crate) fn extract(root: Node, src: &str, out: &mut Collector) {
    let mut scope = Scope::default();
    walk_block_stmts(root, src, out, &mut scope, Context::Module);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Module,
    Class,
    Function,
}

fn walk_block_stmts(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, ctx: Context) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "decorated_definition" => handle_decorated(child, src, out, scope, ctx),
            "function_definition" => handle_fn(child, src, out, scope, ctx == Context::Class),
            "class_definition" => handle_class(child, src, out, scope),
            "type_alias_statement" => handle_type_alias(child, src, out, scope),
            "expression_statement" if ctx != Context::Function => {
                handle_binding_expr_stmt(child, src, out, scope);
            }
            "if_statement" if ctx != Context::Function => {
                handle_block_if(child, src, out, scope, ctx);
            }
            _ => walk(child, src, out, scope),
        }
    }
}

/// 模块或类体内的 `if`（如 `if TYPE_CHECKING:`）：保留外层 `Context`，使分支里的定义和类属性正常入图。
fn handle_block_if(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, ctx: Context) {
    if let Some(cond) = node.child_by_field_name("condition") {
        walk(cond, src, out, scope);
    }
    if let Some(cons) = node.child_by_field_name("consequence") {
        walk_block_stmts(cons, src, out, scope, ctx);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "elif_clause" => {
                if let Some(cond) = child.child_by_field_name("condition") {
                    walk(cond, src, out, scope);
                }
                if let Some(cons) = child.child_by_field_name("consequence") {
                    walk_block_stmts(cons, src, out, scope, ctx);
                }
            }
            "else_clause" => {
                if let Some(body) = child.child_by_field_name("body") {
                    walk_block_stmts(body, src, out, scope, ctx);
                }
            }
            _ => {}
        }
    }
}

fn handle_decorated(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, ctx: Context) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "decorator" => walk_decorator(child, src, out, scope),
            "function_definition" => handle_fn(child, src, out, scope, ctx == Context::Class),
            "class_definition" => handle_class(child, src, out, scope),
            _ => walk(child, src, out, scope),
        }
    }
}

fn walk_decorator(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "identifier" => {
                let name = node_text(child, src);
                if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                    out.add_ref_full(
                        name,
                        RefKind::Call,
                        line_of(child),
                        Some(RefForm::Free),
                        None,
                    );
                }
            }
            "attribute" => walk_call_attr(child, src, out, scope),
            "call" => handle_call(child, src, out, scope),
            _ => walk(child, src, out, scope),
        }
    }
}

fn py_header_sig(src: &str, node: Node, body: Option<Node>) -> String {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == ":" {
            return header_sig(src, node.start_byte(), child.end_byte(), None);
        }
    }
    header_sig(src, node.start_byte(), node.end_byte(), body)
}

fn handle_fn(node: Node, src: &str, out: &mut Collector, scope: &mut Scope, is_method: bool) {
    let body = node.child_by_field_name("body");
    if let Some(name) = node.child_by_field_name("name") {
        let kind = if is_method {
            DefKind::Method
        } else {
            DefKind::Fn
        };
        let sig = py_header_sig(src, node, body);
        out.add_def(node_text(name, src), kind, line_of(name), sig);
    }
    scope.push();
    if let Some(params) = node.child_by_field_name("parameters") {
        walk_params(params, src, out, scope);
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        walk_type(ret, src, out);
    }
    if let Some(b) = body {
        walk_block_stmts(b, src, out, scope, Context::Function);
    }
    scope.pop();
}

fn handle_class(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let body = node.child_by_field_name("body");
    let class_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_string());
    if let Some(name) = node.child_by_field_name("name") {
        let sig = py_header_sig(src, node, body);
        out.add_def(node_text(name, src), DefKind::Class, line_of(name), sig);
    }
    if let Some(supers) = node.child_by_field_name("superclasses") {
        walk_type(supers, src, out);
    }
    if let Some(b) = body {
        if let Some(c) = class_name {
            out.push_container(format!("class {c}"));
            walk_block_stmts(b, src, out, scope, Context::Class);
            out.pop_container();
        } else {
            walk_block_stmts(b, src, out, scope, Context::Class);
        }
    }
}

fn handle_type_alias(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(left) = node.child_by_field_name("left")
        && let Some(ident) = find_first_ident(left)
    {
        let sig = line_sig(src, node.start_byte(), node.end_byte());
        out.add_def(node_text(ident, src), DefKind::Type, line_of(ident), sig);
    }
    if let Some(right) = node.child_by_field_name("right") {
        walk_type(right, src, out);
    }
    let _ = scope;
}

fn handle_binding_expr_stmt(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "assignment"
            && let Some(left) = child.child_by_field_name("left")
            && left.kind() == "identifier"
        {
            let name = node_text(left, src);
            let is_const = name.chars().all(|c| !c.is_alphabetic() || c.is_uppercase());
            let kind = if is_const {
                DefKind::Const
            } else {
                DefKind::Var
            };
            let sig = line_sig(src, child.start_byte(), child.end_byte());
            out.add_def(name, kind, line_of(left), sig);
            if let Some(ty) = child.child_by_field_name("type") {
                walk_type(ty, src, out);
            }
            if let Some(right) = child.child_by_field_name("right") {
                walk(right, src, out, scope);
            }
            return;
        }
        walk(child, src, out, scope);
    }
}

/// 抽取 f-string（及拼接字符串）里 `{...}` 插值表达式中的引用，跳过纯文本字面量。
fn walk_string_interpolations(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "interpolation" | "format_expression" => {
                if let Some(expr) = child.child_by_field_name("expression") {
                    walk(expr, src, out, scope);
                }
                let mut ic = child.walk();
                for sub in child.children(&mut ic) {
                    if sub.kind() == "format_specifier" {
                        walk_string_interpolations(sub, src, out, scope);
                    }
                }
            }
            "string" | "concatenated_string" | "format_specifier" => {
                walk_string_interpolations(child, src, out, scope);
            }
            _ => {}
        }
    }
}

fn walk(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    match node.kind() {
        "comment" | "string_content" | "escape_sequence" | "string_start" | "string_end" => {
            return;
        }
        "string" | "concatenated_string" => {
            walk_string_interpolations(node, src, out, scope);
            return;
        }
        "import_statement" => return handle_import(node, src, out),
        "import_from_statement" => return handle_import_from(node, src, out),
        "call" => return handle_call(node, src, out, scope),
        "type" => return walk_type(node, src, out),
        "keyword_argument" => {
            if let Some(val) = node.child_by_field_name("value") {
                walk(val, src, out, scope);
            }
            return;
        }
        "assignment" => {
            if let Some(ty) = node.child_by_field_name("type") {
                walk_type(ty, src, out);
            }
            if let Some(right) = node.child_by_field_name("right") {
                walk(right, src, out, scope);
            }
            if let Some(left) = node.child_by_field_name("left") {
                bind_target(left, src, out, scope);
            }
            return;
        }
        "as_pattern" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "as_pattern_target" {
                    bind_target(child, src, out, scope);
                } else {
                    walk(child, src, out, scope);
                }
            }
            return;
        }
        "except_clause" => {
            scope.push();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, src, out, scope);
            }
            scope.pop();
            return;
        }
        "lambda" => {
            scope.push();
            if let Some(params) = node.child_by_field_name("parameters") {
                walk_params(params, src, out, scope);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope);
            }
            scope.pop();
            return;
        }
        "list_comprehension"
        | "set_comprehension"
        | "dictionary_comprehension"
        | "generator_expression" => {
            scope.push();
            let mut cursor = node.walk();
            // 先绑定各 `for_in_clause` 的循环变量，再遍历主体表达式。
            for child in node.children(&mut cursor) {
                if child.kind() == "for_in_clause" {
                    if let Some(right) = child.child_by_field_name("right") {
                        walk(right, src, out, scope);
                    }
                    if let Some(left) = child.child_by_field_name("left") {
                        bind_target(left, src, out, scope);
                    }
                }
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() != "for_in_clause" {
                    walk(child, src, out, scope);
                }
            }
            scope.pop();
            return;
        }
        "for_statement" => {
            if let Some(right) = node.child_by_field_name("right") {
                walk(right, src, out, scope);
            }
            if let Some(left) = node.child_by_field_name("left") {
                bind_target(left, src, out, scope);
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, src, out, scope);
            }
            if let Some(alt) = node.child_by_field_name("alternative") {
                walk(alt, src, out, scope);
            }
            return;
        }
        "attribute" => {
            if let Some(obj) = node.child_by_field_name("object") {
                let is_instance = is_instance_expr(obj, src, scope);
                walk(obj, src, out, scope);
                if !is_instance && let Some(attr) = node.child_by_field_name("attribute") {
                    out.add_ref(node_text(attr, src), RefKind::Value, line_of(attr));
                }
            }
            return;
        }
        "identifier" => {
            let name = node_text(node, src);
            if !SKIP_IDENTS.contains(&name) && !scope.is_local(name) {
                out.add_ref(name, RefKind::Value, line_of(node));
            }
            return;
        }
        "function_definition" => return handle_fn(node, src, out, scope, false),
        "class_definition" => return handle_class(node, src, out, scope),
        "decorated_definition" => {
            return handle_decorated(node, src, out, scope, Context::Function);
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, src, out, scope);
    }
}

fn handle_call(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    if let Some(func) = node.child_by_field_name("function") {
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
            "attribute" => walk_call_attr(func, src, out, scope),
            _ => walk(func, src, out, scope),
        }
    }
    if let Some(args) = node.child_by_field_name("arguments") {
        walk(args, src, out, scope);
    }
}

fn walk_call_attr(attr_node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut form = RefForm::Member;
    let mut qualifier = None;
    if let Some(obj) = attr_node.child_by_field_name("object") {
        let obj_text = node_text(obj, src).trim();
        if obj_text == "self" || obj_text == "cls" {
            form = RefForm::Method;
            qualifier = Some(obj_text.to_string());
        } else if is_dotted_ident(obj) {
            let root = obj_text.split('.').next().unwrap_or("");
            if !scope.is_local(root) {
                qualifier = Some(obj_text.to_string());
            }
        }
        walk(obj, src, out, scope);
    }
    if let Some(attr) = attr_node.child_by_field_name("attribute") {
        out.add_ref_full(
            node_text(attr, src),
            RefKind::Call,
            line_of(attr),
            Some(form),
            qualifier,
        );
    }
}

fn is_dotted_ident(node: Node) -> bool {
    match node.kind() {
        "identifier" => true,
        "attribute" => node
            .child_by_field_name("object")
            .is_some_and(is_dotted_ident),
        _ => false,
    }
}

fn is_instance_expr(node: Node, src: &str, scope: &Scope) -> bool {
    match node.kind() {
        "identifier" => {
            let text = node_text(node, src);
            text == "self" || text == "cls" || scope.is_local(text)
        }
        "attribute" => node
            .child_by_field_name("object")
            .is_some_and(|obj| is_instance_expr(obj, src, scope)),
        "call" | "subscript" | "parenthesized_expression" => true,
        _ => false,
    }
}

fn handle_import(node: Node, src: &str, out: &mut Collector) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "dotted_name" => collect_dotted_import(child, src, out),
            "aliased_import" => {
                if let Some(name) = child.child_by_field_name("name") {
                    collect_dotted_import(name, src, out);
                }
            }
            _ => {}
        }
    }
}

fn handle_import_from(node: Node, src: &str, out: &mut Collector) {
    if let Some(module) = node.child_by_field_name("module_name") {
        collect_dotted_import(module, src, out);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child) == node.child_by_field_name("module_name") {
            continue;
        }
        match child.kind() {
            "dotted_name" => collect_dotted_import(child, src, out),
            "aliased_import" => {
                if let Some(name) = child.child_by_field_name("name") {
                    collect_dotted_import(name, src, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_dotted_import(node: Node, src: &str, out: &mut Collector) {
    if node.kind() == "identifier" {
        out.add_ref(node_text(node, src), RefKind::Import, line_of(node));
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_dotted_import(child, src, out);
    }
}

fn walk_type(node: Node, src: &str, out: &mut Collector) {
    match node.kind() {
        "comment" | "string" => return,
        "identifier" => {
            let name = node_text(node, src);
            if !BUILTIN_TYPES.contains(&name) && !SKIP_IDENTS.contains(&name) {
                out.add_ref(name, RefKind::Type, line_of(node));
            }
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_type(child, src, out);
    }
}

fn walk_params(params: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        match child.kind() {
            "identifier" => scope.bind(node_text(child, src)),
            "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
                if let Some(ty) = child.child_by_field_name("type") {
                    walk_type(ty, src, out);
                }
                if let Some(val) = child.child_by_field_name("value") {
                    walk(val, src, out, scope);
                }
                if let Some(name) = child.child_by_field_name("name") {
                    scope.bind(node_text(name, src));
                } else if let Some(ident) = find_first_ident(child) {
                    scope.bind(node_text(ident, src));
                }
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                if let Some(ident) = find_first_ident(child) {
                    scope.bind(node_text(ident, src));
                }
            }
            _ => {}
        }
    }
}

fn bind_target(node: Node, src: &str, out: &mut Collector, scope: &mut Scope) {
    match node.kind() {
        "identifier" => scope.bind(node_text(node, src)),
        "attribute" | "subscript" => walk(node, src, out, scope),
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                bind_target(child, src, out, scope);
            }
        }
    }
}

fn find_first_ident(node: Node) -> Option<Node> {
    if node.kind() == "identifier" {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = find_first_ident(child) {
            return Some(found);
        }
    }
    None
}
