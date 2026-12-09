//! Python 调用方可见签名规范化（普通与关键字参数名算签名，`/` 前仅位置参数与 `*`/`**` 内部名不算）。

use super::{canon_tokens, find_first_kind, has_header_error, text, ts_language};
use crate::model::Lang;
use tree_sitter::{Node, Parser};

pub(super) fn canon_fn(parser: &mut Parser, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let header = if trimmed.ends_with(':') {
        trimmed.to_string()
    } else {
        format!("{trimmed}:")
    };
    let src = format!("{header}\n    pass\n");
    parser.set_language(&ts_language(Lang::Python)).ok()?;
    let tree = parser.parse(&src, None)?;
    let fn_node = find_first_kind(tree.root_node(), &["function_definition"])?;
    let body = fn_node.child_by_field_name("body");
    if has_header_error(fn_node, body) {
        return None;
    }
    let is_async = fn_node.child(0).is_some_and(|c| c.kind() == "async");
    let name = fn_node.child_by_field_name("name").map(|n| text(n, &src))?;
    let mut out = String::new();
    if is_async {
        out.push_str("async ");
    }
    out.push_str("def ");
    out.push_str(name);
    if let Some(tp) = fn_node.child_by_field_name("type_parameters") {
        out.push_str(&canon_tokens(tp, &src, false));
    }
    let params = fn_node
        .child_by_field_name("parameters")
        .map(|p| canon_params(p, &src))
        .unwrap_or_default();
    out.push('(');
    out.push_str(&params.join(", "));
    out.push(')');
    if let Some(ret) = fn_node.child_by_field_name("return_type") {
        out.push_str(" -> ");
        out.push_str(&canon_tokens(ret, &src, false));
    }
    Some(out)
}

fn canon_params(params: Node, src: &str) -> Vec<String> {
    let mut c = params.walk();
    let children: Vec<Node> = params.named_children(&mut c).collect();
    let mut pos_only = children.iter().any(|n| n.kind() == "positional_separator");
    let mut out = Vec::new();
    for ch in children {
        match ch.kind() {
            "positional_separator" => {
                out.push("/".to_string());
                pos_only = false;
            }
            "keyword_separator" | "list_splat_pattern" => out.push("*".to_string()),
            "dictionary_splat_pattern" => out.push("**".to_string()),
            "identifier" => {
                let name = if pos_only { "_" } else { text(ch, src) };
                out.push(name.to_string());
            }
            "typed_parameter" => out.push(canon_typed_param(ch, src, pos_only)),
            "default_parameter" => {
                let raw_name = ch
                    .child_by_field_name("name")
                    .map(|n| text(n, src))
                    .unwrap_or("_");
                let name = if pos_only { "_" } else { raw_name };
                out.push(format!("{name} ="));
            }
            "typed_default_parameter" => {
                let raw_name = ch
                    .child_by_field_name("name")
                    .map(|n| text(n, src))
                    .unwrap_or("_");
                let name = if pos_only { "_" } else { raw_name };
                let ty = ch
                    .child_by_field_name("type")
                    .map(|t| canon_tokens(t, src, false))
                    .unwrap_or_default();
                out.push(format!("{name}: {ty} ="));
            }
            _ => {}
        }
    }
    out
}

fn canon_typed_param(node: Node, src: &str, pos_only: bool) -> String {
    let ty = node
        .child_by_field_name("type")
        .map(|t| canon_tokens(t, src, false))
        .unwrap_or_default();
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        if Some(ch) == node.child_by_field_name("type") {
            continue;
        }
        match ch.kind() {
            "list_splat_pattern" => return format!("*: {ty}"),
            "dictionary_splat_pattern" => return format!("**: {ty}"),
            "identifier" => {
                let name = if pos_only { "_" } else { text(ch, src) };
                return format!("{name}: {ty}");
            }
            _ => {}
        }
    }
    format!("_: {ty}")
}
