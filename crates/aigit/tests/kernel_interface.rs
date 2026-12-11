//! Verify `docs/plugins/kernel-interface/README.md` stays in exact sync with:
//! 1. Every request `op` dispatched in `crates/aigit-core/src/request/dispatch.rs`;
//! 2. Every `aigit.*` git config key read in `crates/aigit-core/src` and `crates/aigit/src`.

mod source_scan;

use source_scan::{Tok, collect_rs_files, repo_root, tokenize_prod};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

const FAIL_HINT: &str = "改了内核接口：先过 AGENTS.md 里往内核加接口的三问，再更新 docs/plugins/kernel-interface/README.md";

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

/// Parse the `op` and `aigit.*` markdown tables from `docs/plugins/kernel-interface/README.md`.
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
            "docs/plugins/kernel-interface/README.md 重复列出了 `{name}`"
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

/// Parameter sets extracted for one request `op` from `REQUEST_SPECS` in `request/spec.rs`.
#[derive(Debug, Default, PartialEq, Eq)]
struct SpecParams {
    params: BTreeSet<String>,
    expect: BTreeSet<String>,
    with: BTreeSet<String>,
}

/// Extract per-op parameter allowlists (`params`, `expect`, `with`) from
/// `REQUEST_SPECS` in `crates/aigit-core/src/request/spec.rs`.
fn extract_request_specs(src: &str) -> BTreeMap<String, SpecParams> {
    let t = tokenize_prod(src);
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i + 1 < t.len() {
        if t[i] == Tok::Ident("RequestSpec".into()) && t[i + 1] == Tok::Punct('{') {
            let (end, op, spec) = parse_spec_struct(&t, i + 2);
            if let Some(op) = op {
                assert!(
                    out.insert(op.clone(), spec).is_none(),
                    "REQUEST_SPECS 重复定义了 op `{op}`"
                );
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn parse_spec_struct(t: &[Tok], mut i: usize) -> (usize, Option<String>, SpecParams) {
    let mut op = None;
    let mut spec = SpecParams::default();
    let mut depth = 1usize;
    while i < t.len() && depth > 0 {
        if depth == 1
            && let Tok::Ident(field) = &t[i]
            && i + 1 < t.len()
            && t[i + 1] == Tok::Punct(':')
        {
            match field.as_str() {
                "op" if i + 2 < t.len() => {
                    if let Tok::Str(s) = &t[i + 2] {
                        op = Some(s.clone());
                        i += 3;
                        continue;
                    }
                }
                "params" => {
                    let (next, vals) = parse_str_slice(t, i + 2);
                    spec.params = vals;
                    i = next;
                    continue;
                }
                "expect" => {
                    let (next, vals) = parse_str_slice(t, i + 2);
                    spec.expect = vals;
                    i = next;
                    continue;
                }
                "with" => {
                    let (next, vals) = parse_str_slice(t, i + 2);
                    spec.with = vals;
                    i = next;
                    continue;
                }
                _ => {}
            }
        }
        match &t[i] {
            Tok::Punct('{') | Tok::Punct('(') | Tok::Punct('[') => depth += 1,
            Tok::Punct('}') | Tok::Punct(')') | Tok::Punct(']') => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    (i, op, spec)
}

fn parse_str_slice(t: &[Tok], mut i: usize) -> (usize, BTreeSet<String>) {
    let mut set = BTreeSet::new();
    while i < t.len() && t[i] != Tok::Punct('[') {
        i += 1;
    }
    if i >= t.len() {
        return (i, set);
    }
    i += 1;
    let mut depth = 1usize;
    while i < t.len() && depth > 0 {
        match &t[i] {
            Tok::Punct('[') => depth += 1,
            Tok::Punct(']') => depth -= 1,
            Tok::Str(s) if depth == 1 => {
                set.insert(s.clone());
            }
            _ => {}
        }
        i += 1;
    }
    (i, set)
}

#[test]
fn kernel_interface_doc_matches_dispatch_ops_and_aigit_configs() {
    let root = repo_root();
    let doc_dir = root.join("docs/plugins/kernel-interface");
    let doc_path = doc_dir.join("README.md");
    let doc = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", doc_path.display()));
    for entry in
        fs::read_dir(&doc_dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", doc_dir.display()))
    {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("md") {
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            assert!(
                text.lines().count() <= 200,
                "{} 超过 200 行（当前 {} 行）",
                path.display(),
                text.lines().count()
            );
        }
    }

    let dispatch_src =
        fs::read_to_string(root.join("crates/aigit-core/src/request/dispatch.rs")).unwrap();
    let code_ops = extract_dispatch_ops(&dispatch_src);
    assert!(!code_ops.is_empty(), "未能从 dispatch.rs 提取出任何 op");

    let spec_src = fs::read_to_string(root.join("crates/aigit-core/src/request/spec.rs")).unwrap();
    let specs = extract_request_specs(&spec_src);
    let spec_ops: BTreeSet<String> = specs.keys().cloned().collect();
    assert_eq!(
        spec_ops, code_ops,
        "request/spec.rs 的 REQUEST_SPECS 与 dispatch.rs 的 op 不一致"
    );
    for (op, spec) in &specs {
        assert!(
            spec.params.contains("op") && spec.params.contains("protocol"),
            "REQUEST_SPECS[{op}] 缺少基础参数 op/protocol: {:?}",
            spec.params
        );
    }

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

    let sample_specs = r#"
        const REQUEST_SPECS: &[RequestSpec] = &[
            RequestSpec {
                op: "alpha",
                is_write: false,
                queue_lock: false,
                params: &[("op", Ty::Str), ("protocol", Ty::Int), ("with", Ty::With)],
                expect: &[],
                with: &["dir", "queue"],
            },
            RequestSpec {
                op: "beta",
                is_write: true,
                queue_lock: true,
                params: &[("op", Ty::Str), ("protocol", Ty::Int), ("expect", Ty::Expect)],
                expect: &[("main", ExpectTy::Str)],
                with: &[],
            },
        ];
    "#;
    let parsed = extract_request_specs(sample_specs);
    assert_eq!(
        parsed["alpha"],
        SpecParams {
            params: BTreeSet::from(["op".into(), "protocol".into(), "with".into()]),
            expect: BTreeSet::new(),
            with: BTreeSet::from(["dir".into(), "queue".into()]),
        }
    );
    assert_eq!(
        parsed["beta"],
        SpecParams {
            params: BTreeSet::from(["op".into(), "protocol".into(), "expect".into()]),
            expect: BTreeSet::from(["main".into()]),
            with: BTreeSet::new(),
        }
    );
}

mod common;
#[path = "kernel_interface/contract.rs"]
mod contract;
