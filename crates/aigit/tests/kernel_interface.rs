//! Verify `docs/plugins/kernel-interface.md` stays in exact sync with:
//! 1. Every request `op` dispatched in `crates/aigit-core/src/request/dispatch.rs`;
//! 2. Every `aigit.*` git config key read in `crates/aigit-core/src` and `crates/aigit/src`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const FAIL_HINT: &str =
    "改了内核接口：先过 AGENTS.md 里往内核加接口的三问，再更新 docs/plugins/kernel-interface.md";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve workspace root")
}

/// Token stream stripped of comments and `#[cfg(test)]` items, keeping only
/// string literals, identifiers, and punctuation needed for structural scans.
#[derive(Debug, PartialEq, Eq)]
enum Tok {
    Str(String),
    Ident(String),
    Punct(char),
}

fn tokenize_prod(src: &str) -> Vec<Tok> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut raw = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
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
            raw.push(Tok::Str(s));
            i = next;
        } else if b == b'"' {
            let (s, next) = read_quoted_string(bytes, i);
            raw.push(Tok::Str(s));
            i = next;
        } else if b == b'\'' {
            i = skip_char_or_lifetime(bytes, i);
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            raw.push(Tok::Ident(src[start..i].to_string()));
        } else {
            raw.push(Tok::Punct(b as char));
            i += 1;
        }
    }
    strip_cfg_test(raw)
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
fn strip_cfg_test(tokens: Vec<Tok>) -> Vec<Tok> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if is_cfg_test_attr(&tokens, i) {
            i += 7; // `#` `[` `cfg` `(` `test` `)` `]`
            i = skip_guarded_item(&tokens, i);
        } else {
            out.push(match &tokens[i] {
                Tok::Str(s) => Tok::Str(s.clone()),
                Tok::Ident(s) => Tok::Ident(s.clone()),
                Tok::Punct(c) => Tok::Punct(*c),
            });
            i += 1;
        }
    }
    out
}

fn is_cfg_test_attr(t: &[Tok], i: usize) -> bool {
    i + 6 < t.len()
        && t[i] == Tok::Punct('#')
        && t[i + 1] == Tok::Punct('[')
        && t[i + 2] == Tok::Ident("cfg".into())
        && t[i + 3] == Tok::Punct('(')
        && t[i + 4] == Tok::Ident("test".into())
        && t[i + 5] == Tok::Punct(')')
        && t[i + 6] == Tok::Punct(']')
}

fn skip_guarded_item(t: &[Tok], mut i: usize) -> usize {
    // Skip any stacked attributes on the same `#[cfg(test)]` item.
    while i + 1 < t.len() && t[i] == Tok::Punct('#') && t[i + 1] == Tok::Punct('[') {
        i += 2;
        let mut depth = 1usize;
        while i < t.len() && depth > 0 {
            match t[i] {
                Tok::Punct('[') => depth += 1,
                Tok::Punct(']') => depth -= 1,
                _ => {}
            }
            i += 1;
        }
    }
    while i < t.len() {
        match t[i] {
            Tok::Punct(';') => return i + 1,
            Tok::Punct('{') => {
                i += 1;
                let mut depth = 1usize;
                while i < t.len() && depth > 0 {
                    match t[i] {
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

/// Extract every literal string pattern from `match op { ... }` blocks in `dispatch.rs`.
fn extract_dispatch_ops(src: &str) -> BTreeSet<String> {
    let t = tokenize_prod(src);
    let mut ops = BTreeSet::new();
    let mut i = 0;
    while i + 2 < t.len() {
        if t[i] == Tok::Ident("match".into())
            && t[i + 1] == Tok::Ident("op".into())
            && t[i + 2] == Tok::Punct('{')
        {
            i = scan_match_arms(&t, i + 3, &mut ops);
        } else {
            i += 1;
        }
    }
    ops
}

fn scan_match_arms(t: &[Tok], mut i: usize, ops: &mut BTreeSet<String>) -> usize {
    let mut depth = 1usize;
    let mut in_pattern = true;
    let mut in_guard = false;
    let mut arm_start = false;
    let mut arm_is_block = false;
    while i < t.len() && depth > 0 {
        if depth == 1 && in_pattern {
            match &t[i] {
                Tok::Punct('}') => return i + 1,
                Tok::Ident(id) if id == "if" => {
                    in_guard = true;
                    i += 1;
                }
                Tok::Punct('=') if i + 1 < t.len() && t[i + 1] == Tok::Punct('>') => {
                    in_pattern = false;
                    in_guard = false;
                    arm_start = true;
                    arm_is_block = false;
                    i += 2;
                }
                Tok::Str(s) if !in_guard => {
                    ops.insert(s.clone());
                    i += 1;
                }
                Tok::Punct('{') | Tok::Punct('(') | Tok::Punct('[') => {
                    depth += 1;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        if arm_start {
            arm_start = false;
            arm_is_block = t[i] == Tok::Punct('{');
        }
        match &t[i] {
            Tok::Punct('{') | Tok::Punct('(') | Tok::Punct('[') => {
                depth += 1;
                i += 1;
            }
            Tok::Punct('}') => {
                depth -= 1;
                i += 1;
                if depth == 1 && arm_is_block {
                    if i < t.len() && t[i] == Tok::Punct(',') {
                        i += 1;
                    }
                    in_pattern = true;
                }
            }
            Tok::Punct(')') | Tok::Punct(']') => {
                depth -= 1;
                i += 1;
            }
            Tok::Punct(',') if depth == 1 => {
                in_pattern = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    i
}

/// Extract all `aigit.*` git config keys referenced as string literals in production code.
fn extract_aigit_configs_in_src(src: &str, out: &mut BTreeSet<String>) {
    for tok in tokenize_prod(src) {
        if let Tok::Str(s) = tok
            && let Some(key) = normalize_aigit_config_key(&s)
        {
            out.insert(key);
        }
    }
}

fn normalize_aigit_config_key(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("aigit.")?;
    if rest.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for seg in rest.split('.') {
        if seg.is_empty() {
            return None;
        }
        if seg.starts_with('{') && seg.ends_with('}') && !seg[1..seg.len() - 1].contains(['{', '}'])
        {
            parts.push("<name>");
        } else if seg.bytes().all(|b| b.is_ascii_alphanumeric()) {
            parts.push(seg);
        } else {
            return None;
        }
    }
    Some(format!("aigit.{}", parts.join(".")))
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn extract_aigit_configs(dirs: &[PathBuf]) -> BTreeSet<String> {
    let mut files = Vec::new();
    for d in dirs {
        collect_rs_files(d, &mut files);
    }
    let mut keys = BTreeSet::new();
    for f in files {
        let src = fs::read_to_string(&f).unwrap_or_else(|e| panic!("read {}: {e}", f.display()));
        extract_aigit_configs_in_src(&src, &mut keys);
    }
    keys
}

/// Parse the `op` and `aigit.*` markdown tables from `docs/plugins/kernel-interface.md`.
fn parse_interface_doc(doc: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut section = "";
    let mut ops = BTreeSet::new();
    let mut configs = BTreeSet::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            if trimmed.contains("请求") {
                section = "ops";
            } else if trimmed.contains("配置") {
                section = "configs";
            } else {
                section = "";
            }
            continue;
        }
        if section.is_empty() || !trimmed.starts_with('|') {
            continue;
        }
        let first_col = trimmed.split('|').nth(1).unwrap_or("").trim();
        let Some(name) = first_col
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
        else {
            continue;
        };
        if name == "op" {
            continue;
        }
        let target = if section == "ops" {
            &mut ops
        } else {
            &mut configs
        };
        assert!(
            target.insert(name.to_string()),
            "docs/plugins/kernel-interface.md 重复列出了 `{name}`"
        );
    }
    (ops, configs)
}

fn diff_sets(label: &str, code: &BTreeSet<String>, doc: &BTreeSet<String>) -> Option<String> {
    let missing: Vec<&str> = code.difference(doc).map(String::as_str).collect();
    let extra: Vec<&str> = doc.difference(code).map(String::as_str).collect();
    if missing.is_empty() && extra.is_empty() {
        return None;
    }
    Some(format!(
        "{label}不一致：代码里有但清单缺={missing:?}，清单里多出={extra:?}"
    ))
}

#[test]
fn kernel_interface_doc_matches_dispatch_ops_and_aigit_configs() {
    let root = repo_root();
    let doc_path = root.join("docs/plugins/kernel-interface.md");
    let doc = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", doc_path.display()));
    assert!(
        doc.lines().count() <= 200,
        "docs/plugins/kernel-interface.md 超过 200 行（当前 {} 行）",
        doc.lines().count()
    );

    let dispatch_src =
        fs::read_to_string(root.join("crates/aigit-core/src/request/dispatch.rs")).unwrap();
    let code_ops = extract_dispatch_ops(&dispatch_src);
    assert!(!code_ops.is_empty(), "未能从 dispatch.rs 提取出任何 op");

    let code_configs = extract_aigit_configs(&[
        root.join("crates/aigit-core/src"),
        root.join("crates/aigit/src"),
    ]);
    assert!(!code_configs.is_empty(), "未能提取出任何 aigit.* 配置");

    let (doc_ops, doc_configs) = parse_interface_doc(&doc);
    let mut diffs = Vec::new();
    if let Some(d) = diff_sets("请求 op", &code_ops, &doc_ops) {
        diffs.push(d);
    }
    if let Some(d) = diff_sets("配置 aigit.*", &code_configs, &doc_configs) {
        diffs.push(d);
    }
    assert!(diffs.is_empty(), "{FAIL_HINT}\n{}", diffs.join("\n"));
}

#[test]
fn extractor_detects_added_ops_and_configs_and_ignores_tests_and_comments() {
    let sample_dispatch = r#"
        fn execute_read() {
            match op {
                // "commented_op" => {},
                "alpha" => { let _ = "nested_str"; },
                "beta" if cond => if flag { handle("a") } else { handle("b") },
                other => err(other),
            }
        }
        #[cfg(test)]
        mod tests {
            fn fake() { match op { "test_only_op" => {} } }
        }
    "#;
    let ops = extract_dispatch_ops(sample_dispatch);
    assert_eq!(
        ops,
        BTreeSet::from(["alpha".to_string(), "beta".to_string()])
    );

    let sample_cfg = r#"
        // "aigit.inComment"
        const A: &str = "aigit.realKey";
        fn f(name: &str) -> String { format!("aigit.{name}.program") }
        fn g() { let _ = "aigit."; let _ = "aigit@aigit.local"; let _ = "aigit.realKey 报错"; }
        #[cfg(test)]
        mod tests {
            const B: &str = "aigit.testOnlyKey";
        }
    "#;
    let mut cfgs = BTreeSet::new();
    extract_aigit_configs_in_src(sample_cfg, &mut cfgs);
    assert_eq!(
        cfgs,
        BTreeSet::from([
            "aigit.<name>.program".to_string(),
            "aigit.realKey".to_string(),
        ])
    );
}
