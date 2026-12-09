//! Rust 调用方可见签名规范化。

use super::{canon_tokens, find_first_kind, has_header_error, text, ts_language};
use crate::model::Lang;
use tree_sitter::{Node, Parser};

pub(super) fn canon_fn(parser: &mut Parser, raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_end_matches('{')
        .trim_end_matches(';')
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let src = format!("{trimmed} {{}}");
    parser.set_language(&ts_language(Lang::Rust)).ok()?;
    let tree = parser.parse(&src, None)?;
    let fn_node = find_first_kind(tree.root_node(), &["function_item"])?;
    let body = fn_node.child_by_field_name("body");
    if has_header_error(fn_node, body) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = fn_node.walk();
    for ch in fn_node.children(&mut cursor) {
        match ch.kind() {
            "visibility_modifier" => {
                let v = canon_tokens(ch, &src, false);
                if v != "pub(self)" {
                    parts.push(v);
                }
            }
            "function_modifiers" => {
                let m = canon_tokens(ch, &src, false);
                if !m.is_empty() {
                    parts.push(m);
                }
            }
            _ => {}
        }
    }
    let name = fn_node.child_by_field_name("name").map(|n| text(n, &src))?;
    let mut head = format!("fn {name}");
    if let Some(tp) = fn_node.child_by_field_name("type_parameters") {
        head.push_str(&canon_tokens(tp, &src, false));
    }
    let params = fn_node
        .child_by_field_name("parameters")
        .map(|p| canon_params(p, &src))
        .unwrap_or_default();
    head.push('(');
    head.push_str(&params.join(", "));
    head.push(')');
    if let Some(ret) = fn_node.child_by_field_name("return_type") {
        let r = canon_tokens(ret, &src, false);
        if r != "()" {
            head.push_str(" -> ");
            head.push_str(&r);
        }
    }
    let mut wc = fn_node.walk();
    for ch in fn_node.children(&mut wc) {
        if ch.kind() == "where_clause" {
            let preds = canon_where(ch, &src);
            if !preds.is_empty() {
                head.push_str(" where ");
                head.push_str(&preds.join(", "));
            }
        }
    }
    parts.push(head);
    Some(parts.join(" "))
}

fn canon_params(params: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = params.walk();
    for ch in params.named_children(&mut cursor) {
        match ch.kind() {
            "self_parameter" => out.push(canon_self(ch, src)),
            "parameter" => {
                let is_self_pat = ch
                    .child_by_field_name("pattern")
                    .is_some_and(|p| pat_is_self(p, src));
                if let Some(ty) = ch.child_by_field_name("type") {
                    let t = canon_tokens(ty, src, false);
                    if is_self_pat {
                        out.push(format!("self: {t}"));
                    } else {
                        out.push(t);
                    }
                }
            }
            "variadic_parameter" => out.push("...".to_string()),
            _ => {}
        }
    }
    out
}

fn pat_is_self(pat: Node, src: &str) -> bool {
    match pat.kind() {
        "self" => true,
        "mut_pattern" => {
            let mut c = pat.walk();
            pat.named_children(&mut c).any(|n| pat_is_self(n, src))
        }
        _ => text(pat, src).trim() == "self",
    }
}

fn canon_self(node: Node, src: &str) -> String {
    let mut has_amp = false;
    let mut has_mut = false;
    let mut lifetime: Option<&str> = None;
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        match ch.kind() {
            "&" => has_amp = true,
            "mutable_specifier" => has_mut = true,
            "lifetime" => lifetime = Some(text(ch, src).trim()),
            _ => {}
        }
    }
    if has_amp {
        let mut s = String::from("&");
        if let Some(lt) = lifetime {
            s.push_str(lt);
            s.push(' ');
        }
        if has_mut {
            s.push_str("mut ");
        }
        s.push_str("self");
        return s;
    }
    if let Some(ty) = node.child_by_field_name("type") {
        return format!("self: {}", canon_tokens(ty, src, false));
    }
    "self".to_string()
}

fn canon_where(node: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for ch in node.named_children(&mut cursor) {
        if ch.kind() == "where_predicate" {
            out.push(canon_tokens(ch, src, false));
        }
    }
    out
}
