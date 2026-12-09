//! TypeScript / JavaScript / TSX / JSX 调用方可见签名规范化。

use super::{canon_tokens, find_first_kind, has_direct_token, has_header_error, text, ts_language};
use crate::model::Lang;
use tree_sitter::{Node, Parser};

pub(super) fn canon_fn(parser: &mut Parser, lang: Lang, raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_end_matches('{')
        .trim_end_matches(';')
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    parser.set_language(&ts_language(lang)).ok()?;
    let candidates = [
        format!("{trimmed} {{}}"),
        format!("class __C {{ {trimmed} {{}} }}"),
        format!("interface __I {{ {trimmed}; }}"),
        format!("class __C {{ {trimmed}; }}"),
    ];
    for src in candidates {
        let Some(tree) = parser.parse(&src, None) else {
            continue;
        };
        if let Some(res) = extract_sig(tree.root_node(), &src) {
            return Some(res);
        }
    }
    None
}

fn extract_sig(root: Node, src: &str) -> Option<String> {
    const FN_KINDS: &[&str] = &[
        "function_declaration",
        "generator_function_declaration",
        "function_signature",
        "method_definition",
        "method_signature",
        "abstract_method_signature",
        "arrow_function",
        "function_expression",
    ];
    let fn_node = find_first_kind(root, FN_KINDS)?;
    let body = fn_node.child_by_field_name("body");
    if has_header_error(root, body) {
        return None;
    }
    let mut mods = collect_modifiers(root, fn_node, src);
    if fn_node.kind() == "generator_function_declaration" || has_direct_token(fn_node, "*") {
        mods.push("*".to_string());
    }
    let name = fn_name(root, fn_node, src).unwrap_or("");
    let tp = fn_node
        .child_by_field_name("type_parameters")
        .map(|n| canon_tokens(n, src, true))
        .unwrap_or_default();
    let params = canon_params(fn_node, src);
    let ret = fn_node
        .child_by_field_name("return_type")
        .map(|r| format!(": {}", canon_type_annot(r, src)))
        .unwrap_or_default();
    let mut head = format!("fn {name}{tp}({}){ret}", params.join(", "));
    if let Some(var_ty) = var_type_if_untyped(root, fn_node, src, &params, &ret) {
        head = format!("fn {name}: {var_ty}");
    }
    if mods.is_empty() {
        Some(head)
    } else {
        Some(format!("{} {head}", mods.join(" ")))
    }
}

fn collect_modifiers(root: Node, fn_node: Node, src: &str) -> Vec<String> {
    let mut mods = Vec::new();
    if let Some(exp) = find_first_kind(root, &["export_statement"]) {
        mods.push("export".to_string());
        if has_direct_token(exp, "default") {
            mods.push("default".to_string());
        }
    }
    let holder =
        find_first_kind(root, &["public_field_definition", "field_definition"]).unwrap_or(fn_node);
    let mut c = holder.walk();
    for ch in holder.children(&mut c) {
        match ch.kind() {
            "accessibility_modifier" => {
                let m = text(ch, src).trim();
                if matches!(m, "private" | "protected") {
                    mods.push(m.to_string());
                }
            }
            "static" | "abstract" | "async" | "get" | "set" => {
                let s = ch.kind().to_string();
                if !mods.contains(&s) {
                    mods.push(s);
                }
            }
            _ => {}
        }
    }
    if holder.id() != fn_node.id()
        && has_direct_token(fn_node, "async")
        && !mods.iter().any(|m| m == "async")
    {
        mods.push("async".to_string());
    }
    mods
}

fn fn_name<'a>(root: Node, fn_node: Node, src: &'a str) -> Option<&'a str> {
    if let Some(n) = fn_node.child_by_field_name("name") {
        return Some(text(n, src));
    }
    for kind in [
        "variable_declarator",
        "public_field_definition",
        "field_definition",
    ] {
        if let Some(holder) = find_first_kind(root, &[kind])
            && let Some(n) = holder.child_by_field_name("name")
        {
            return Some(text(n, src));
        }
    }
    None
}

fn var_type_if_untyped(
    root: Node,
    fn_node: Node,
    src: &str,
    params: &[String],
    ret: &str,
) -> Option<String> {
    if !matches!(fn_node.kind(), "arrow_function" | "function_expression") {
        return None;
    }
    if !ret.is_empty() || params.iter().any(|p| p != "_" && p != "?: _") {
        return None;
    }
    let decl = find_first_kind(
        root,
        &[
            "variable_declarator",
            "public_field_definition",
            "field_definition",
        ],
    )?;
    let ty = decl.child_by_field_name("type")?;
    Some(canon_type_annot(ty, src))
}

pub(super) fn canon_params(fn_node: Node, src: &str) -> Vec<String> {
    if let Some(params) = fn_node.child_by_field_name("parameters") {
        let mut out = Vec::new();
        let mut c = params.walk();
        for ch in params.named_children(&mut c) {
            if let Some(p) = canon_one_param(ch, src) {
                out.push(p);
            }
        }
        return out;
    }
    if fn_node.child_by_field_name("parameter").is_some() {
        return vec!["_".to_string()];
    }
    vec![]
}

fn canon_one_param(param: Node, src: &str) -> Option<String> {
    let ty = param
        .child_by_field_name("type")
        .map(|t| canon_type_annot(t, src));
    let ty_s = ty.as_deref().unwrap_or("_");
    // 构造器参数属性（如 `constructor(public id: string)`）会直接暴露同名字段，保留可见性与属性名。
    let prop_prefix = param_property_prefix(param, src);
    match param.kind() {
        "required_parameter" => {
            let pat = param.child_by_field_name("pattern");
            if let Some(prefix) = prop_prefix {
                let opt = if param.child_by_field_name("value").is_some() {
                    "?"
                } else {
                    ""
                };
                return Some(format!("{prefix}{opt}: {ty_s}"));
            }
            let is_this = pat.is_some_and(|p| p.kind() == "this" || text(p, src).trim() == "this");
            if is_this {
                return Some(match &ty {
                    Some(t) => format!("this: {t}"),
                    None => "this".to_string(),
                });
            }
            if pat.is_some_and(|p| p.kind() == "rest_pattern") {
                return Some(format!("...{ty_s}"));
            }
            let has_default = param.child_by_field_name("value").is_some();
            Some(if has_default {
                format!("?: {ty_s}")
            } else {
                ty_s.to_string()
            })
        }
        "optional_parameter" => Some(match prop_prefix {
            Some(prefix) => format!("{prefix}?: {ty_s}"),
            None => format!("?: {ty_s}"),
        }),
        "identifier" | "object_pattern" | "array_pattern" => Some("_".to_string()),
        "rest_pattern" => Some("..._".to_string()),
        "assignment_pattern" => Some("?: _".to_string()),
        _ => None,
    }
}

fn param_property_prefix(param: Node, src: &str) -> Option<String> {
    let mut mods = Vec::new();
    let mut c = param.walk();
    for ch in param.children(&mut c) {
        if matches!(ch.kind(), "accessibility_modifier" | "readonly") {
            mods.push(text(ch, src).trim());
        }
    }
    if mods.is_empty() {
        return None;
    }
    let name = param
        .child_by_field_name("pattern")
        .map(|p| text(p, src).trim())
        .unwrap_or("_");
    Some(format!("{} {name}", mods.join(" ")))
}

fn canon_type_annot(node: Node, src: &str) -> String {
    let raw = canon_tokens(node, src, true);
    raw.strip_prefix(": ")
        .or_else(|| raw.strip_prefix(':'))
        .unwrap_or(&raw)
        .trim()
        .to_string()
}
