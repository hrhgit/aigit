//! Workspace-wide hard guard banning string-matching on human-facing error or
//! status prose in production Rust code (`AGENTS.md`).
//!
//! Auto-discovers every active member from the root `Cargo.toml` (excluding
//! `exclude` entries) and scans every production `.rs` file under `<member>/src/`.
//! Machine control flow must branch on structured fields, error codes, or enums
//! rather than inspecting `.message`/`.detail`/`.warning`/`.note`, `.to_string()`,
//! or CJK prose literals.

#[path = "source_scan/mod.rs"]
mod source_scan;
#[path = "source_scan/test_targets.rs"]
mod test_targets;

use source_scan::{Tok, collect_rs_files, repo_root, tokenize_prod_with_lines};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// External third-party CLI/host error-text matches where the external tool
/// exposes no structured code. Strictly monotonic (count may only shrink,
/// never grow); ZERO internal aigit or plugin entries are permitted.
const KNOWN_EXTERNAL_MATCHES: &[(&str, usize, &str)] = &[];

const PROSE_FIELDS: &[&str] = &["message", "detail", "warning", "note"];
const MATCH_METHODS: &[&str] = &[
    "contains",
    "starts_with",
    "ends_with",
    "find",
    "strip_prefix",
    "strip_suffix",
    "replace",
    "replacen",
];
const WRAP_ZERO_ARG: &[&str] = &[
    "as_str",
    "as_deref",
    "trim",
    "trim_start",
    "trim_end",
    "to_lowercase",
    "to_ascii_lowercase",
    "to_string",
    "unwrap_or_default",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    file: String,
    line: usize,
    rule: &'static str,
    detail: String,
}

fn parse_toml_string_array(toml: &str, section: &str, key: &str) -> Vec<String> {
    let mut in_section = false;
    let mut in_array = false;
    let mut out = Vec::new();
    for raw_line in toml.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == section;
            in_array = false;
            continue;
        }
        if !in_section {
            continue;
        }
        let body = if in_array {
            line
        } else if let Some(rest) = line.strip_prefix(key)
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && let Some(after_br) = after_eq.trim_start().strip_prefix('[')
        {
            in_array = true;
            after_br
        } else {
            continue;
        };
        let mut rest = body;
        while let Some(q1) = rest.find('"') {
            let after = &rest[q1 + 1..];
            let Some(q2) = after.find('"') else { break };
            out.push(after[..q2].to_string());
            rest = &after[q2 + 1..];
        }
        if body.contains(']') {
            in_array = false;
        }
    }
    out
}

fn workspace_members(root: &Path) -> Vec<String> {
    let cargo = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    let excluded: BTreeSet<String> = parse_toml_string_array(&cargo, "[workspace]", "exclude")
        .into_iter()
        .collect();
    let members: Vec<String> = parse_toml_string_array(&cargo, "[workspace]", "members")
        .into_iter()
        .filter(|m| !excluded.contains(m))
        .collect();
    assert!(
        !members.is_empty(),
        "root Cargo.toml has no [workspace] members"
    );
    members
}

/// Whether `rel` (relative to workspace root, `/` separators) is a pure
/// unit-test module file under `src/` (`tests.rs`, `*_tests.rs`, `src/**/tests/**`).
fn is_test_only_src_file(rel: &str) -> bool {
    let path = Path::new(rel);
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name == "tests.rs" || name.ends_with("_tests.rs") {
        return true;
    }
    let mut after_src = false;
    for comp in path.components() {
        let s = comp.as_os_str().to_str().unwrap_or("");
        if after_src && s == "tests" {
            return true;
        }
        if s == "src" {
            after_src = true;
        }
    }
    false
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// Machine code token allowed for `.reason == "<code>"` (e.g. `"conflict"`, `"landed"`).
fn is_machine_code(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_punct(t: &[(usize, Tok)], i: usize, c: char) -> bool {
    t.get(i).is_some_and(|(_, tok)| *tok == Tok::Punct(c))
}

fn ident_at(t: &[(usize, Tok)], i: usize) -> Option<&str> {
    match t.get(i) {
        Some((_, Tok::Ident(s))) => Some(s.as_str()),
        _ => None,
    }
}

fn str_at(t: &[(usize, Tok)], i: usize) -> Option<&str> {
    match t.get(i) {
        Some((_, Tok::Str(s))) => Some(s.as_str()),
        _ => None,
    }
}

/// Advance past zero or more benign view/adapter chains such as
/// `.as_str()`, `.as_deref()`, `.trim()`, `.to_lowercase()`, `.unwrap_or("")`.
fn skip_wrappers(t: &[(usize, Tok)], mut j: usize) -> usize {
    loop {
        if is_punct(t, j, '.')
            && let Some(m) = ident_at(t, j + 1)
            && is_punct(t, j + 2, '(')
        {
            if WRAP_ZERO_ARG.contains(&m) && is_punct(t, j + 3, ')') {
                j += 4;
                continue;
            }
            if m == "unwrap_or" {
                let end = skip_balanced_parens(t, j + 2);
                j = end;
                continue;
            }
        }
        break;
    }
    j
}

fn skip_balanced_parens(t: &[(usize, Tok)], open_idx: usize) -> usize {
    if !is_punct(t, open_idx, '(') {
        return open_idx;
    }
    let mut depth = 1usize;
    let mut i = open_idx + 1;
    while i < t.len() && depth > 0 {
        match t[i].1 {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

/// Extract a non-empty string literal from `== "..."` / `!= "..."` or `Some("...")`.
fn eq_non_empty_str(t: &[(usize, Tok)], j: usize) -> Option<&str> {
    if !(is_punct(t, j, '=') || is_punct(t, j, '!')) || !is_punct(t, j + 1, '=') {
        return None;
    }
    let k = j + 2;
    if let Some(s) = str_at(t, k).filter(|s| !s.is_empty()) {
        return Some(s);
    }
    if ident_at(t, k) == Some("Some")
        && is_punct(t, k + 1, '(')
        && let Some(s) = str_at(t, k + 2).filter(|s| !s.is_empty())
        && is_punct(t, k + 3, ')')
    {
        return Some(s);
    }
    None
}

fn scan_source(file: &str, src: &str, hits: &mut Vec<Hit>) {
    let t = tokenize_prod_with_lines(src);
    for i in 0..t.len() {
        check_prose_field(file, &t, i, hits);
        check_json_prose(file, &t, i, hits);
        check_cjk_match(file, &t, i, hits);
        check_to_string_match(file, &t, i, hits);
    }
}

fn check_prose_field(file: &str, t: &[(usize, Tok)], i: usize, hits: &mut Vec<Hit>) {
    if !is_punct(t, i, '.') || is_punct(t, i + 2, '(') {
        return;
    }
    let Some(field) = ident_at(t, i + 1) else {
        return;
    };
    if !PROSE_FIELDS.contains(&field) && field != "reason" {
        return;
    }
    let line = t[i].0;
    let j = skip_wrappers(t, i + 2);
    if is_punct(t, j, '.')
        && let Some(method) = ident_at(t, j + 1)
        && MATCH_METHODS.contains(&method)
        && is_punct(t, j + 2, '(')
    {
        hits.push(Hit {
            file: file.into(),
            line,
            rule: "prose-field-method",
            detail: format!(".{field}..{method}(...)"),
        });
    } else if let Some(lit) = eq_non_empty_str(t, j)
        && (field != "reason" || !is_machine_code(lit))
    {
        hits.push(Hit {
            file: file.into(),
            line,
            rule: "prose-field-eq",
            detail: format!(".{field} ==/!= {lit:?}"),
        });
    }
}

fn check_json_prose(file: &str, t: &[(usize, Tok)], i: usize, hits: &mut Vec<Hit>) {
    if !is_punct(t, i, '[') || !is_punct(t, i + 2, ']') {
        return;
    }
    let Some(field) = str_at(t, i + 1).filter(|f| PROSE_FIELDS.contains(f)) else {
        return;
    };
    let line = t[i].0;
    let j = skip_wrappers(t, i + 3);
    if is_punct(t, j, '.')
        && let Some(method) = ident_at(t, j + 1)
        && MATCH_METHODS.contains(&method)
        && is_punct(t, j + 2, '(')
    {
        hits.push(Hit {
            file: file.into(),
            line,
            rule: "json-prose-method",
            detail: format!("[{field:?}]..{method}(...)"),
        });
    } else if let Some(lit) = eq_non_empty_str(t, j) {
        hits.push(Hit {
            file: file.into(),
            line,
            rule: "json-prose-eq",
            detail: format!("[{field:?}] ==/!= {lit:?}"),
        });
    }
}

fn check_cjk_match(file: &str, t: &[(usize, Tok)], i: usize, hits: &mut Vec<Hit>) {
    let line = t[i].0;
    if is_punct(t, i, '.')
        && let Some(method) = ident_at(t, i + 1)
        && MATCH_METHODS.contains(&method)
        && is_punct(t, i + 2, '(')
    {
        let mut depth = 1usize;
        let mut j = i + 3;
        while j < t.len() && depth > 0 {
            match &t[j].1 {
                Tok::Punct('(') => depth += 1,
                Tok::Punct(')') => depth -= 1,
                // For `.replace(needle, replacement)` / `.replacen(needle, repl, n)`,
                // only the first argument is matched; later args are output text.
                Tok::Punct(',') if depth == 1 => break,
                Tok::Str(s) if depth == 1 && has_cjk(s) => {
                    hits.push(Hit {
                        file: file.into(),
                        line,
                        rule: "cjk-prose-match",
                        detail: format!(".{method}({s:?})"),
                    });
                    break;
                }
                _ => {}
            }
            j += 1;
        }
    }
    if let Some(lit) = eq_non_empty_str(t, i)
        && has_cjk(lit)
    {
        hits.push(Hit {
            file: file.into(),
            line,
            rule: "cjk-prose-eq",
            detail: format!("==/!= {lit:?}"),
        });
    }
}

fn check_to_string_match(file: &str, t: &[(usize, Tok)], i: usize, hits: &mut Vec<Hit>) {
    if !is_punct(t, i, '.')
        || ident_at(t, i + 1) != Some("to_string")
        || !is_punct(t, i + 2, '(')
        || !is_punct(t, i + 3, ')')
    {
        return;
    }
    let j = skip_wrappers(t, i + 4);
    if is_punct(t, j, '.')
        && let Some(method) = ident_at(t, j + 1)
        && MATCH_METHODS.contains(&method)
        && is_punct(t, j + 2, '(')
    {
        hits.push(Hit {
            file: file.into(),
            line: t[i].0,
            rule: "to-string-match",
            detail: format!(".to_string()..{method}(...)"),
        });
    }
}

/// Ensure skipped `*_tests.rs` / `tests.rs` modules are never declared outside
/// `#[cfg(test)]` in production tokens (prevents hiding production code there).
fn check_no_unguarded_test_mod(file: &str, src: &str, violations: &mut Vec<String>) {
    let t = tokenize_prod_with_lines(src);
    for i in 0..t.len() {
        if ident_at(&t, i) == Some("mod")
            && let Some(name) = ident_at(&t, i + 1)
            && (name == "tests" || name.ends_with("_tests"))
            && is_punct(&t, i + 2, ';')
        {
            violations.push(format!(
                "{file}:{}: `mod {name};` appears in production code without `#[cfg(test)]`",
                t[i].0
            ));
        }
    }
}

fn check_hits(hits: &[Hit], allowlist: &[(&str, usize, &str)]) -> Vec<String> {
    let mut by_file: BTreeMap<&str, Vec<&Hit>> = BTreeMap::new();
    for h in hits {
        by_file.entry(h.file.as_str()).or_default().push(h);
    }
    let cap: BTreeMap<&str, (usize, &str)> =
        allowlist.iter().map(|&(f, n, why)| (f, (n, why))).collect();
    let mut failures = Vec::new();
    for (file, file_hits) in &by_file {
        let allowed = cap.get(file).map(|(n, _)| *n).unwrap_or(0);
        if file_hits.len() > allowed {
            for h in file_hits {
                failures.push(format!(
                    "{}:{} [{}] {}（禁止匹配给人看的报错/说明文字，请改用结构化字段、错误码或枚举）",
                    h.file, h.line, h.rule, h.detail
                ));
            }
        }
    }
    for (file, &(allowed, why)) in &cap {
        let actual = by_file.get(file).map_or(0, Vec::len);
        if actual < allowed {
            failures.push(format!(
                "{file}: KNOWN_EXTERNAL_MATCHES 允许上限 {allowed} 高于实际 {actual}（{why}），请同步下调或删除"
            ));
        }
    }
    failures
}

#[test]
fn production_code_never_matches_human_prose() {
    let root = repo_root();
    let members = workspace_members(&root);
    let mut hits = Vec::new();
    let mut mod_violations = Vec::new();
    let mut scanned_files = 0usize;

    for member in &members {
        let src_dir = root.join(member).join("src");
        if !src_dir.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        for path in files {
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if is_test_only_src_file(&rel) {
                continue;
            }
            let src = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            scanned_files += 1;
            check_no_unguarded_test_mod(&rel, &src, &mut mod_violations);
            scan_source(&rel, &src, &mut hits);
        }
    }

    let unregistered_tests: Vec<_> = members
        .iter()
        .flat_map(|member| test_targets::check_test_targets(&root.join(member)))
        .collect();
    assert!(
        unregistered_tests.is_empty(),
        "unregistered integration tests:\n{}",
        unregistered_tests.join("\n")
    );

    assert!(
        scanned_files >= 100,
        "unexpectedly few files scanned: {scanned_files}"
    );
    assert!(
        mod_violations.is_empty(),
        "test-only modules must be gated by #[cfg(test)]:\n{}",
        mod_violations.join("\n")
    );
    let failures = check_hits(&hits, KNOWN_EXTERNAL_MATCHES);
    assert!(
        failures.is_empty(),
        "发现 {} 处禁止的报错/说明文本字符串匹配：\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn scanner_catches_forbidden_prose_matches_and_allows_structured_checks() {
    let bad = r#"
fn bad_examples(h: &Res, err: &Err, msg: &str, resp: &Resp, val: &Value, s: &str) {
    let _ = h.message.contains("plan 失败");
    let _ = err.to_string().contains("locked");
    let _ = err.to_string().to_lowercase().starts_with("busy");
    let _ = msg.starts_with("未找到");
    let _ = resp.detail == "bad";
    let _ = resp.warning != "ok";
    let _ = val["message"].as_str().unwrap_or("").contains("oops");
    let _ = resp.reason.contains("conflict");
    let _ = resp.reason == "已有冲突";
    let _ = s.strip_prefix("说明：");
    let _ = s.replace("请加 --main-only", "x");
}
"#;
    let mut bad_hits = Vec::new();
    scan_source("sample_bad.rs", bad, &mut bad_hits);
    let rules: Vec<(&str, &str)> = bad_hits
        .iter()
        .map(|h| (h.rule, h.detail.as_str()))
        .collect();
    let expected = [
        ("prose-field-method", ".message..contains"),
        ("to-string-match", "contains"),
        ("to-string-match", "starts_with"),
        ("cjk-prose-match", "未找到"),
        ("prose-field-eq", ".detail"),
        ("prose-field-eq", ".warning"),
        ("json-prose-method", "message"),
        ("prose-field-method", ".reason..contains"),
        ("prose-field-eq", "已有冲突"),
        ("cjk-prose-match", "说明："),
        ("cjk-prose-match", "请加 --main-only"),
    ];
    for (rule, needle) in expected {
        assert!(
            rules.iter().any(|(r, d)| *r == rule && d.contains(needle)),
            "missing ({rule}, {needle}) in {rules:?}"
        );
    }

    let good = r#"
// h.message.contains("plan 失败");
/* err.to_string().contains("locked") */
fn good_examples(resp: &Resp, msg: &str, note: &Note, p: &str) -> bool {
    let ok = resp.error == "format"
        && !resp.written
        && resp.reason == "conflict"
        && resp.reason.as_deref() != Some("changed")
        && msg.is_empty()
        && resp.message == ""
        && resp.detail != ""
        && !note.told.contains(p);
    let _ = format!("说明：{msg}");
    let _ = msg.replace(p, "[已隐藏]");
    ok
}

#[cfg(test)]
mod tests {
    #[test]
    fn assertions_may_check_human_text() {
        let msg = "未找到程序";
        assert!(msg.starts_with("未找到"));
        assert!(err.message.contains("plan 失败"));
        assert!(err.to_string().contains("locked"));
    }
}
"#;
    let mut good_hits = Vec::new();
    scan_source("sample_good.rs", good, &mut good_hits);
    assert!(good_hits.is_empty(), "false positives: {good_hits:?}");

    // Monotonic allowlist: extra hits fail, stale caps fail.
    let single = vec![Hit {
        file: "ext.rs".into(),
        line: 10,
        rule: "to-string-match",
        detail: ".to_string()..contains(...)".into(),
    }];
    assert!(!check_hits(&single, &[]).is_empty());
    assert!(check_hits(&single, &[("ext.rs", 1, "external tool")]).is_empty());
    assert!(!check_hits(&[], &[("ext.rs", 1, "stale cap")]).is_empty());

    // Unguarded test module detection.
    let mut mod_bad = Vec::new();
    check_no_unguarded_test_mod(
        "a.rs",
        "mod foo_tests;\n#[cfg(test)]\nmod bar_tests;\n",
        &mut mod_bad,
    );
    assert_eq!(mod_bad.len(), 1, "{mod_bad:?}");
    assert!(mod_bad[0].contains("foo_tests"), "{mod_bad:?}");
}
