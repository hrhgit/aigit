//! 调用方可见的签名规范化：比较两版签名时只比调用方看得见的部分，忽略参数名与局部绑定写法。
//!
//! - Rust：保留可见性、`const`/`async`/`unsafe`/`extern`、泛型与 `where` 约束、接收者种类
//!   （`self`/`&self`/`&mut self`/`&'a self`/`self: Type`，忽略 `mut self` 的局部 `mut`）、
//!   参数个数与各自类型、返回类型；忽略形参名、`mut`/`ref` 绑定与模式解构、折行与尾逗号。
//! - Python：保留 `async`、泛型参数、参数名（可按关键字传参）、`/` 与 `*` 分隔、
//!   `*args`/`**kwargs` 形态、类型标注、有无默认值、返回类型；忽略 `/` 前的仅位置参数名、
//!   `*args`/`**kwargs` 内部名、默认值字面量与折行。
//! - TypeScript / TSX / JS / JSX：保留 `export`/`private`/`protected`/`static`/`abstract`/`async`/
//!   `get`/`set`/`*`、泛型与约束、`this` 接收者类型、参数个数/类型/可选性（`?` 或 `=`）/`...`、
//!   返回类型；忽略形参名、解构模式、默认值字面量与折行。

mod python;
mod rust;
#[cfg(test)]
mod tests;
mod typescript;

use crate::model::{DefKind, Lang};
use tree_sitter::{Language, Node, Parser};

/// 返回定义 `signature` 对调用方可见的规范串；非函数/方法或解析失败时规整空白返回。
pub fn caller_signature(lang: Lang, kind: DefKind, signature: &str) -> String {
    let mut parser = Parser::new();
    caller_signature_with(&mut parser, lang, kind, signature)
}

/// 判断同一语言、同一种类的两份签名在调用方可见语义上是否一致。
pub fn same_caller_signature(lang: Lang, kind: DefKind, a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let mut parser = Parser::new();
    caller_signature_with(&mut parser, lang, kind, a)
        == caller_signature_with(&mut parser, lang, kind, b)
}

/// 复用同一个 `Parser` 计算调用方可见签名（供 `diff_signatures` 批量调用）。
pub(crate) fn caller_signature_with(
    parser: &mut Parser,
    lang: Lang,
    kind: DefKind,
    signature: &str,
) -> String {
    if !matches!(kind, DefKind::Fn | DefKind::Method) {
        return normalize_fallback(signature);
    }
    let canon = match lang {
        Lang::Rust => rust::canon_fn(parser, signature),
        Lang::Python => python::canon_fn(parser, signature),
        Lang::TypeScript | Lang::Tsx => typescript::canon_fn(parser, lang, signature),
    };
    canon.unwrap_or_else(|| normalize_fallback(signature))
}

pub(super) fn ts_language(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
    }
}

pub(super) fn text<'a>(node: Node, src: &'a str) -> &'a str {
    src.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

pub(super) fn has_header_error(node: Node, body: Option<Node>) -> bool {
    let stop = body.map_or(node.end_byte(), |b| b.start_byte());
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.start_byte() >= stop {
            continue;
        }
        if cur.is_error() || cur.is_missing() {
            return true;
        }
        if cur.has_error() {
            let mut c = cur.walk();
            for ch in cur.children(&mut c) {
                if ch.start_byte() < stop {
                    stack.push(ch);
                }
            }
        }
    }
    false
}

pub(super) fn find_first_kind<'a>(node: Node<'a>, kinds: &[&str]) -> Option<Node<'a>> {
    if kinds.contains(&node.kind()) {
        return Some(node);
    }
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if let Some(found) = find_first_kind(ch, kinds) {
            return Some(found);
        }
    }
    None
}

pub(super) fn has_direct_token(node: Node, kind: &str) -> bool {
    let mut c = node.walk();
    node.children(&mut c).any(|ch| ch.kind() == kind)
}

/// 抽取节点内的叶子记号并规范化标点空格与尾逗号；`strip_ts_fn_params` 为真时递归剥离 TS 函数类型里的形参名。
pub(super) fn canon_tokens(node: Node, src: &str, strip_ts_fn_params: bool) -> String {
    let mut toks: Vec<String> = Vec::new();
    collect_tokens(node, src, strip_ts_fn_params, &mut toks);
    format_tokens(&toks)
}

fn collect_tokens(node: Node, src: &str, strip_ts_fn_params: bool, out: &mut Vec<String>) {
    match node.kind() {
        "comment" | "line_comment" | "block_comment" => return,
        "lifetime" | "string_literal" | "raw_string_literal" | "char_literal" | "string"
        | "template_string" => {
            let t = text(node, src).trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
            return;
        }
        "function_type" if strip_ts_fn_params => {
            if let Some(tp) = node.child_by_field_name("type_parameters") {
                collect_tokens(tp, src, true, out);
            }
            out.push("(".to_string());
            let params = typescript::canon_params(node, src);
            for (i, p) in params.into_iter().enumerate() {
                if i > 0 {
                    out.push(",".to_string());
                }
                out.push(p);
            }
            out.push(")".to_string());
            out.push("=>".to_string());
            if let Some(ret) = node.child_by_field_name("return_type") {
                collect_tokens(ret, src, true, out);
            }
            return;
        }
        _ => {}
    }
    if node.child_count() == 0 {
        let t = text(node, src).trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
        return;
    }
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        collect_tokens(ch, src, strip_ts_fn_params, out);
    }
}

fn format_tokens(raw: &[String]) -> String {
    let mut filtered: Vec<&str> = Vec::with_capacity(raw.len());
    for (i, tok) in raw.iter().enumerate() {
        if tok == ","
            && raw
                .get(i + 1)
                .is_some_and(|next| matches!(next.as_str(), ")" | "]" | ">" | "}"))
        {
            continue;
        }
        filtered.push(tok.as_str());
    }
    let mut out = String::new();
    for (i, &tok) in filtered.iter().enumerate() {
        if i > 0 {
            let prev = filtered[i - 1];
            let prev_prev = i.checked_sub(2).map(|k| filtered[k]);
            if needs_space(prev_prev, prev, tok) {
                out.push(' ');
            }
        }
        out.push_str(tok);
    }
    out
}

fn needs_space(prev_prev: Option<&str>, prev: &str, cur: &str) -> bool {
    if matches!(
        cur,
        ")" | "]" | ">" | "," | ";" | ":" | "::" | "." | "?" | "!"
    ) {
        return false;
    }
    if matches!(prev, "(" | "[" | "<" | "::" | "." | "~" | "@") {
        return false;
    }
    if cur == "("
        && !matches!(
            prev,
            "=>" | "->"
                | "="
                | ","
                | ":"
                | "+"
                | "|"
                | "&"
                | "where"
                | "for"
                | "impl"
                | "dyn"
                | "return"
        )
    {
        return false;
    }
    if cur == "<"
        && prev
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return false;
    }
    if matches!(prev, "&" | "*") {
        let unary = prev_prev.is_none()
            || matches!(
                prev_prev,
                Some("(" | "[" | "<" | "," | ":" | "->" | "=>" | "=" | "&" | "*")
            );
        if unary {
            return false;
        }
    }
    true
}

fn normalize_fallback(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}
