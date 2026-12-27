//! Shared production-code Rust tokenizer, `use`-tree parser, and source file
//! helpers used by static architecture-guard tests (`kernel_interface`,
//! `kernel_line`).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve workspace root")
}

pub fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Token stream stripped of comments and `#[cfg(test)]` items, keeping only
/// string literals, identifiers, and punctuation needed for structural scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Str(String),
    Ident(String),
    Punct(char),
}

pub fn tokenize_prod(src: &str) -> Vec<Tok> {
    tokenize_prod_with_lines(src)
        .into_iter()
        .map(|(_, tok)| tok)
        .collect()
}

/// Like [`tokenize_prod`], keeping each token's 1-based starting line number.
pub fn tokenize_prod_with_lines(src: &str) -> Vec<(usize, Tok)> {
    strip_cfg_test_with_lines(tokenize_with_lines(src))
}

pub fn tokenize_with_lines(src: &str) -> Vec<(usize, Tok)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut line = 1usize;
    let mut raw = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
        } else if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < bytes.len() && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else if let Some((s, next)) = read_raw_string(bytes, i) {
            let start_line = line;
            line += bytes[i..next].iter().filter(|&&c| c == b'\n').count();
            raw.push((start_line, Tok::Str(s)));
            i = next;
        } else if b == b'"' || (b == b'b' && i + 1 < bytes.len() && bytes[i + 1] == b'"') {
            let start_line = line;
            let quote = if b == b'b' { i + 1 } else { i };
            let (s, next) = read_quoted_string(bytes, quote);
            line += bytes[i..next].iter().filter(|&&c| c == b'\n').count();
            raw.push((start_line, Tok::Str(s)));
            i = next;
        } else if b == b'\'' {
            let next = skip_char_or_lifetime(bytes, i);
            line += bytes[i..next].iter().filter(|&&c| c == b'\n').count();
            i = next;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            raw.push((line, Tok::Ident(src[start..i].to_string())));
        } else {
            raw.push((line, Tok::Punct(b as char)));
            i += 1;
        }
    }
    raw
}

fn read_raw_string(bytes: &[u8], i: usize) -> Option<(String, usize)> {
    let mut j = i;
    if bytes[j] == b'b' {
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'r' {
        return None;
    }
    j += 1;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'"' {
        return None;
    }
    j += 1;
    let start = j;
    while j < bytes.len() {
        if bytes[j] == b'"'
            && j + 1 + hashes <= bytes.len()
            && bytes[j + 1..j + 1 + hashes].iter().all(|&c| c == b'#')
        {
            let text = String::from_utf8_lossy(&bytes[start..j]).into_owned();
            return Some((text, j + 1 + hashes));
        }
        j += 1;
    }
    None
}

fn read_quoted_string(bytes: &[u8], start_quote: usize) -> (String, usize) {
    let mut i = start_quote + 1;
    let mut out = Vec::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1]);
            i += 2;
        } else if bytes[i] == b'"' {
            i += 1;
            break;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), i)
}

fn skip_char_or_lifetime(bytes: &[u8], i: usize) -> usize {
    if i + 1 >= bytes.len() {
        return i + 1;
    }
    if bytes[i + 1] == b'\\' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\'' {
            j += 1;
        }
        return (j + 1).min(bytes.len());
    }
    // Single-char literal `'x'` (ASCII or multi-byte UTF-8) vs lifetime `'a`.
    if let Ok(rest) = std::str::from_utf8(&bytes[i + 1..])
        && let Some(ch) = rest.chars().next()
    {
        let after = i + 1 + ch.len_utf8();
        if after < bytes.len() && bytes[after] == b'\'' {
            return after + 1;
        }
    }
    i + 1
}

/// Drop `#[cfg(test)]` attributes together with the item (`{ ... }` or `;`) they guard.
fn strip_cfg_test_with_lines(tokens: Vec<(usize, Tok)>) -> Vec<(usize, Tok)> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if is_cfg_test_attr(&tokens, i) {
            i += 7; // `#` `[` `cfg` `(` `test` `)` `]`
            i = skip_guarded_item(&tokens, i);
        } else {
            out.push(tokens[i].clone());
            i += 1;
        }
    }
    out
}

fn is_cfg_test_attr(t: &[(usize, Tok)], i: usize) -> bool {
    i + 6 < t.len()
        && t[i].1 == Tok::Punct('#')
        && t[i + 1].1 == Tok::Punct('[')
        && t[i + 2].1 == Tok::Ident("cfg".into())
        && t[i + 3].1 == Tok::Punct('(')
        && t[i + 4].1 == Tok::Ident("test".into())
        && t[i + 5].1 == Tok::Punct(')')
        && t[i + 6].1 == Tok::Punct(']')
}

fn skip_guarded_item(t: &[(usize, Tok)], mut i: usize) -> usize {
    // Skip any stacked attributes on the same `#[cfg(test)]` item.
    while i + 1 < t.len() && t[i].1 == Tok::Punct('#') && t[i + 1].1 == Tok::Punct('[') {
        i += 2;
        let mut depth = 1usize;
        while i < t.len() && depth > 0 {
            match t[i].1 {
                Tok::Punct('[') => depth += 1,
                Tok::Punct(']') => depth -= 1,
                _ => {}
            }
            i += 1;
        }
    }
    while i < t.len() {
        match t[i].1 {
            Tok::Punct(';') => return i + 1,
            Tok::Punct('{') => {
                i += 1;
                let mut depth = 1usize;
                while i < t.len() && depth > 0 {
                    match t[i].1 {
                        Tok::Punct('{') => depth += 1,
                        Tok::Punct('}') => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                return i;
            }
            _ => i += 1,
        }
    }
    i
}

/// One leaf extracted from a Rust `use` tree: full path segments and local alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseLeaf {
    pub path: Vec<String>,
    pub alias: String,
}

/// Parse a Rust `use` tree starting at `i` (after `use` and any leading `::`),
/// expanding `{ ... }`, nested braces, `self`, and `as <alias>`.
pub fn parse_use_tree(t: &[Tok], mut i: usize, prefix: &[String], out: &mut Vec<UseLeaf>) -> usize {
    let mut segs = prefix.to_vec();
    if i < t.len() && t[i] == Tok::Punct('*') {
        return i + 1;
    }
    while i < t.len() {
        let Tok::Ident(ident) = &t[i] else {
            break;
        };
        segs.push(ident.clone());
        i += 1;
        if i + 1 < t.len() && t[i] == Tok::Punct(':') && t[i + 1] == Tok::Punct(':') {
            i += 2;
            if i < t.len() && t[i] == Tok::Punct('{') {
                i += 1;
                while i < t.len() && t[i] != Tok::Punct('}') {
                    let next = parse_use_tree(t, i, &segs, out);
                    i = if next == i { i + 1 } else { next };
                    if t.get(i) == Some(&Tok::Punct(',')) {
                        i += 1;
                    }
                }
                if i < t.len() && t[i] == Tok::Punct('}') {
                    i += 1;
                }
                return i;
            }
            if i < t.len() && t[i] == Tok::Punct('*') {
                return i + 1;
            }
            continue;
        }
        let alias = if i + 1 < t.len() && t[i] == Tok::Ident("as".into()) {
            let name = match &t[i + 1] {
                Tok::Ident(a) => a.clone(),
                _ => "_".to_string(),
            };
            i += 2;
            if segs.last().map(String::as_str) == Some("self") {
                segs.pop();
            }
            name
        } else {
            if segs.last().map(String::as_str) == Some("self") {
                segs.pop();
            }
            segs.last().cloned().unwrap_or_default()
        };
        if !segs.is_empty() && !alias.is_empty() && alias != "_" {
            out.push(UseLeaf { path: segs, alias });
        }
        return i;
    }
    i
}

/// Whether token `use_idx` (`use`) is preceded by `pub` or `pub(...)`.
pub fn is_pub_before_use(t: &[Tok], use_idx: usize) -> bool {
    if use_idx > 0 && t[use_idx - 1] == Tok::Ident("pub".into()) {
        return true;
    }
    if use_idx > 0 && t[use_idx - 1] == Tok::Punct(')') {
        let mut j = use_idx - 1;
        let mut depth = 0usize;
        loop {
            match t[j] {
                Tok::Punct(')') => depth += 1,
                Tok::Punct('(') => {
                    depth -= 1;
                    if depth == 0 {
                        return j > 0 && t[j - 1] == Tok::Ident("pub".into());
                    }
                }
                _ => {}
            }
            if j == 0 {
                break;
            }
            j -= 1;
        }
    }
    false
}
