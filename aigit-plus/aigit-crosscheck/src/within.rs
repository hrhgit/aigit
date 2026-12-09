//! 按行判断一个名字落在代码、注释还是字符串里（供非图文本回退和统计分类使用）。

use crate::names::names_at;

/// 判断 `line` 里第一次出现的名字 `name` 是在 `code`、`comment` 还是 `string` 里。
pub fn within(line: &str, name: &str) -> &'static str {
    let Some((pos, _)) = names_at(line).find(|(_, n)| *n == name) else {
        return "code";
    };
    within_at(line, pos)
}

/// 判断 `line` 里位于字节偏移 `pos` 处的名字是在 `code`、`comment` 还是 `string` 里。
///
/// 不分语言、不解析语法，只看这一行从开头到 `pos`：
/// - 去掉开头空白后以 `*` 开头（块注释的中间行）算 `comment`。
/// - 在字符串外遇到 `//`、`#`、`--`（后跟空白或行尾）算 `comment`；遇到 `/*` 或 `<!--` 进入块注释，
///   同行遇到 `*/` 或 `-->` 结束，未结束前算 `comment`。
///   唯一例外：`#` 后面紧跟 ASCII 字母、`[`、`!`（如 `#include`、`#define`、`#[...]`、`#!`）不当成注释。
/// - 在字符串外遇到 `"`、`'`、`` ` `` 进入字符串，内部处理 `\` 转义，遇到同种引号结束，未结束前算 `string`。
/// - 其余算 `code`。
///
/// 已知偏差（不为它们加特例）：
/// - 跨行块注释里不以 `*` 开头的行、跨行字符串的续行会判错（只看当前这一行）。
/// - 把 `#` 或 `'` 用于非注释/非字符串的写法（如 Rust 生命周期 `'a`、原始字符串 `r#"..."#`、
///   某些语言里的 `#` 或 `-- `）会判错。
/// - 行首解引用 `*p = ...` 会被当成块注释中间行。
pub fn within_at(line: &str, pos: usize) -> &'static str {
    if line.trim_start().starts_with('*') {
        return "comment";
    }
    enum Mode {
        Code,
        Str(u8),
        Block,
        Html,
    }
    let bytes = line.as_bytes();
    let end = pos.min(bytes.len());
    let mut mode = Mode::Code;
    let mut i = 0;
    while i < end {
        match mode {
            Mode::Code => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    return "comment";
                }
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    mode = Mode::Block;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'#' {
                    let keep = matches!(
                        bytes.get(i + 1),
                        Some(b) if b.is_ascii_alphabetic() || *b == b'[' || *b == b'!'
                    );
                    if !keep {
                        return "comment";
                    }
                }
                if bytes[i] == b'-'
                    && bytes.get(i + 1) == Some(&b'-')
                    && bytes.get(i + 2).is_none_or(|b| b.is_ascii_whitespace())
                {
                    return "comment";
                }
                if bytes[i..].starts_with(b"<!--") {
                    mode = Mode::Html;
                    i += 4;
                    continue;
                }
                if matches!(bytes[i], b'"' | b'\'' | b'`') {
                    mode = Mode::Str(bytes[i]);
                }
                i += 1;
            }
            Mode::Str(q) => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    mode = Mode::Code;
                }
                i += 1;
            }
            Mode::Block => {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    mode = Mode::Code;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            Mode::Html => {
                if bytes[i..].starts_with(b"-->") {
                    mode = Mode::Code;
                    i += 3;
                    continue;
                }
                i += 1;
            }
        }
    }
    match mode {
        Mode::Code => "code",
        Mode::Str(_) => "string",
        Mode::Block | Mode::Html => "comment",
    }
}
