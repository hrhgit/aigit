//! Guard the line between the CLI (`crates/aigit/src`) and the kernel library
//! (`crates/aigit-core`): every direct use of `Store` members or kernel module
//! items must match `docs/core/kernel-line.md` (only fewer, never more).

mod bindings;
mod meta;
mod scan;
#[path = "../source_scan/mod.rs"]
mod source_scan;

use bindings::find_non_store_bindings;
use meta::{extract_impl_pub_fns, extract_pub_struct_fields, load_kernel_meta};
use scan::{CrateReexports, collect_file_imports, scan_cli_dir, scan_parsed_files, scan_tokens};
use source_scan::{repo_root, tokenize_prod};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const VALID_CATEGORIES: &[&str] = &["记号", "读", "步骤", "借"];
const ALLOWED_STORE_FILE: &str = "crates/aigit/src/center/handle.rs";
const KNOWN_STORE_BINDING_EXCEPTIONS: &[(&str, &str)] = &[];
const FIXED_BOUNDARY: &[(&str, usize)] = &[
    ("request::PROTOCOL", 2),
    ("request::check", 1),
    ("request::handle", 1),
    ("store.done", 1),
    ("store::Store", 4),
    // Transitional format 1 -> 2 upgrade (removed once /srv/aigit is on format 2 + one stable release).
    ("upgrade::run", 1),
];
/// Existing CLI references to kernel-owned data files (`state.db`, `queue.lock`,
/// `refresh.lock`). Monotonic cap: counts may shrink, never grow or appear in new files.
const KNOWN_KERNEL_PATHS: &[(&str, &str, usize)] = &[
    ("crates/aigit/src/center/mod.rs", "state.db", 4),
    ("crates/aigit/src/main.rs", "state.db", 1),
    // Transitional format 1 -> 2 upgrade (removed together with `crates/aigit/src/upgrade.rs`).
    ("crates/aigit/src/upgrade.rs", "queue.lock", 1),
    ("crates/aigit/src/upgrade.rs", "refresh.lock", 1),
    ("crates/aigit/src/upgrade.rs", "state.db", 2),
];

fn parse_kernel_line_doc(doc: &str) -> BTreeMap<String, (usize, String, String)> {
    let mut rows = BTreeMap::new();
    for (idx, line) in doc.lines().enumerate() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cols.len() < 5 {
            continue;
        }
        let Some(entry) = cols[1].strip_prefix('`').and_then(|s| s.strip_suffix('`')) else {
            continue;
        };
        let count: usize = cols[2].parse().unwrap_or_else(|e| {
            panic!(
                "docs/core/kernel-line.md 第 {} 行处数不是整数 {:?}: {e}",
                idx + 1,
                cols[2]
            )
        });
        let category = cols[3];
        assert!(
            VALID_CATEGORIES.contains(&category),
            "docs/core/kernel-line.md 第 {} 行 `{entry}` 的分类 {:?} 不在四类 {VALID_CATEGORIES:?} 里",
            idx + 1,
            category
        );
        let reason = cols[4];
        assert!(
            !reason.is_empty(),
            "docs/core/kernel-line.md 第 {} 行 `{entry}` 必须写明“为什么还在”",
            idx + 1
        );
        assert!(
            rows.insert(
                entry.to_string(),
                (count, category.to_string(), reason.to_string())
            )
            .is_none(),
            "docs/core/kernel-line.md 重复列出了 `{entry}`"
        );
    }
    rows
}

fn diff_counts(
    code: &BTreeMap<String, usize>,
    doc: &BTreeMap<String, (usize, String, String)>,
) -> Vec<String> {
    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for k in code.keys() {
        all_keys.insert(k.as_str());
    }
    for k in doc.keys() {
        all_keys.insert(k.as_str());
    }
    let mut diffs = Vec::new();
    for key in all_keys {
        let m = code.get(key).copied().unwrap_or(0);
        let n = doc.get(key).map(|(c, _, _)| *c).unwrap_or(0);
        if m > n {
            diffs.push(format!(
                "命令行又多了一处直接用内核的 {key}（清单 {n} 处，现在 {m} 处）。命令行这一层要经请求和内核来往（docs/plan.md 第 3 步）：改成发请求；请求里没有要的东西就停下写进报告，不要加这一处。"
            ));
        } else if m < n {
            diffs.push(format!(
                "{key} 少了（清单 {n} 处，现在 {m} 处）：把 docs/core/kernel-line.md 里这一行的数改成 {m}，成 0 就删掉这一行。"
            ));
        }
    }
    diffs
}

fn check_kernel_paths(
    found: &BTreeMap<(String, String), usize>,
    known: &[(&str, &str, usize)],
) -> Vec<String> {
    let cap: BTreeMap<(&str, &str), usize> = known.iter().map(|&(f, p, n)| ((f, p), n)).collect();
    let mut violations = Vec::new();
    for ((file, path), &actual) in found {
        let allowed = cap
            .get(&(file.as_str(), path.as_str()))
            .copied()
            .unwrap_or(0);
        if actual > allowed {
            violations.push(format!(
                "命令行在 {file} 多了直接拼内核数据文件路径 `{path}`（已知上限 {allowed} 处，现在 {actual} 处）。只许少不许多。"
            ));
        }
    }
    violations
}

#[test]
fn kernel_line_doc_matches_cli_direct_kernel_uses() {
    let root = repo_root();
    let doc_path = root.join("docs/core/kernel-line.md");
    let doc = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", doc_path.display()));
    assert!(
        doc.lines().count() <= 200,
        "docs/core/kernel-line.md 超过 200 行（当前 {} 行）",
        doc.lines().count()
    );

    let meta = load_kernel_meta(&root);
    assert!(!meta.store_members.is_empty(), "未能从内核提取 Store 成员");
    let report = scan_cli_dir(&root, &meta);
    let doc_rows = parse_kernel_line_doc(&doc);
    assert!(
        !doc_rows.is_empty(),
        "docs/core/kernel-line.md 未解析出清单行"
    );

    let diffs = diff_counts(&report.counts, &doc_rows);
    assert!(diffs.is_empty(), "\n{}", diffs.join("\n"));

    let expected_boundary: BTreeMap<String, usize> = FIXED_BOUNDARY
        .iter()
        .map(|(k, v)| ((*k).to_string(), *v))
        .collect();
    assert_eq!(
        report.counts,
        expected_boundary,
        "命令行和内核的线已经收完，清单只许保留固定边界这 {} 项，不许再加直接调用",
        FIXED_BOUNDARY.len()
    );

    assert_eq!(
        report.store_files,
        BTreeSet::from([ALLOWED_STORE_FILE.to_string()]),
        "内核 Store 只许出现在把手文件 {ALLOWED_STORE_FILE} 里，实际出现在：{:?}",
        report.store_files
    );

    let expected_exc: Vec<(String, String)> = KNOWN_STORE_BINDING_EXCEPTIONS
        .iter()
        .map(|(f, n)| ((*f).to_string(), (*n).to_string()))
        .collect();
    assert_eq!(
        report.non_store_bindings, expected_exc,
        "crates/aigit/src 里 Store 参数或 let 绑定只许叫 store（已知例外仅 {expected_exc:?}）"
    );

    let path_violations = check_kernel_paths(&report.kernel_paths, KNOWN_KERNEL_PATHS);
    assert!(
        path_violations.is_empty(),
        "\n{}",
        path_violations.join("\n")
    );
}

#[test]
fn scanner_handles_imports_whitespace_shadowing_and_exclusions() {
    let mut meta = load_kernel_meta(&repo_root());
    meta.store_members.insert("meta".into());
    meta.store_members.insert("dir".into());
    let sample = r##"
        // store.meta("in_comment"); aigit_core::queue::run(store, &after);
        /* store.dir; hook::programs(); */
        use aigit_core::{
            Store as CoreStore,
            Git,
            Error,
            Result,
            trailers,
            git::{self, Ident},
            platform,
            error::err,
            names,
            hook::{self, Called as HookCalled, Places},
            store::{self as core_store, MAIN, now as clock},
        };
        use aigit_core::locks::LockGuard;

        fn demo(store: &CoreStore, g: &Git, opt: Option<CoreStore>) -> Result<()> {
            let _ = "store.meta aigit_core::queue::run";
            let _ = r#"store.dir hook::Program"#;
            let _ = opt.as_ref();
            let _ = store.as_ref();
            let _ = store.git.rev("HEAD");
            let _ = store . meta ( "a" );
            let _ = self.store
                .
                meta("b");
            let _ = c.store.dir;
            let _ = (core_store::MAIN, MAIN, clock());
            let _ = (HookCalled::OnEvent, Places::of(store), hook::plain("x"));
            let _ = LockGuard::try_take(&store.dir);
            let _ = aigit_core::Store::open(p);
            let _ = aigit_core::advance::advance(store, &aigit_core::advance::Ask { x: 1 });
            let _ = (git::is_id("a"), Ident::default(), platform::home_dir(), err("a", "b"), trailers::CHANGE, names::MACHINE_META);
            let clock = clock();
            let _ = clock + 1;
            let _ = Moved { clock: Some(1) };
            match x {
                Raced { clock } => { let _ = Moved { clock }; }
            }
            Ok(())
        }

        #[cfg(test)]
        mod tests {
            fn fake(store: &CoreStore) {
                let _ = store.meta("ignored");
                let _ = aigit_core::queue::run(store, &|_| {});
            }
        }
    "##;
    let toks = tokenize_prod(sample);
    let imports = collect_file_imports(
        &meta,
        &["crate".into()],
        &toks,
        &CrateReexports::new(),
        None,
    );
    let mut counts = BTreeMap::new();
    scan_tokens(&meta, &toks, &imports, &mut counts);

    let expected = BTreeMap::from([
        ("advance::Ask".into(), 1),
        ("advance::advance".into(), 1),
        ("hook::Called".into(), 1),
        ("hook::Places".into(), 1),
        ("hook::plain".into(), 1),
        ("locks::LockGuard".into(), 1),
        ("store.dir".into(), 2),
        ("store.meta".into(), 2),
        ("store::MAIN".into(), 2),
        ("store::Store".into(), 3),
        ("store::now".into(), 2),
    ]);
    assert_eq!(counts, expected);
}

#[test]
fn scanner_tracks_reexports_bindings_and_diff_messages() {
    let meta = load_kernel_meta(&repo_root());
    let mod_a = "pub(crate) use aigit_core::store::{lock_at, try_take};";
    let mod_b = "use super::{lock_at, try_take}; fn f() { let _ = try_take(&lock_at(p)); }";
    let parsed = vec![
        (
            "a/mod.rs".to_string(),
            vec!["crate".into(), "a".into()],
            tokenize_prod(mod_a),
        ),
        (
            "a/b.rs".to_string(),
            vec!["crate".into(), "a".into(), "b".into()],
            tokenize_prod(mod_b),
        ),
    ];
    let reexport_report = scan_parsed_files(&meta, &parsed);
    assert_eq!(
        reexport_report.counts,
        BTreeMap::from([("store::lock_at".into(), 1), ("store::try_take".into(), 1)])
    );

    let sample = r#"
        use aigit_core::Store;
        fn ok(store: &Store, _: &Store) {
            let store = Store::open(p).unwrap();
            let store = Store::open_with(git).unwrap();
            let _ = store.dir;
        }
        fn bad<'a>(s: &Store, m: &mut Store, lt: &'a Store, own: Store) {
            let x: &Store = s;
            let y = Store::discover(p).unwrap();
            let Ok(z) = Store::init(p, p, None) else { return };
            let w = Store::open_with(git).unwrap();
        }
    "#;
    let toks = tokenize_prod(sample);
    let imports = collect_file_imports(
        &meta,
        &["crate".into()],
        &toks,
        &CrateReexports::new(),
        None,
    );
    assert_eq!(
        find_non_store_bindings(&toks, &imports),
        vec!["s", "m", "lt", "own", "x", "y", "z", "w"]
    );

    let doc = "| 用到的 | 几处 | 哪一类 | 为什么还在 |\r\n|---|---|---|---|\r\n| `store.meta` | 2 | 记号 | 示例原因 |\r\n| `hook::run` | 3 | 借 | 示例原因 |\r\n";
    let parsed_doc = parse_kernel_line_doc(doc);
    let code = BTreeMap::from([
        ("store.meta".into(), 4),
        ("hook::run".into(), 1),
        ("queue::run".into(), 1),
    ]);
    assert_eq!(
        diff_counts(&code, &parsed_doc),
        vec![
            "hook::run 少了（清单 3 处，现在 1 处）：把 docs/core/kernel-line.md 里这一行的数改成 1，成 0 就删掉这一行。",
            "命令行又多了一处直接用内核的 queue::run（清单 0 处，现在 1 处）。命令行这一层要经请求和内核来往（docs/plan.md 第 3 步）：改成发请求；请求里没有要的东西就停下写进报告，不要加这一处。",
            "命令行又多了一处直接用内核的 store.meta（清单 2 处，现在 4 处）。命令行这一层要经请求和内核来往（docs/plan.md 第 3 步）：改成发请求；请求里没有要的东西就停下写进报告，不要加这一处。",
        ]
    );

    let fake_core = r#"
        pub struct Store {
            pub dir: PathBuf,
            pub(crate) db: Connection,
            pub(super) hidden: bool,
            priv_field: i32,
        }
        impl Store {
            pub fn meta(&self) {}
            pub(crate) fn write(&self) {}
            pub(super) fn helper(&self) {}
            fn private(&self) {}
        }
    "#;
    let core_toks = tokenize_prod(fake_core);
    let mut members = extract_pub_struct_fields(&core_toks, "Store");
    extract_impl_pub_fns(&core_toks, "Store", &mut members);
    assert_eq!(
        members,
        BTreeSet::from(["dir".to_string(), "meta".to_string()])
    );
}

#[test]
#[should_panic(expected = "不在四类")]
fn doc_parser_rejects_unknown_category() {
    let bad_doc = "| 用到的 | 几处 | 哪一类 | 为什么还在 |\n|---|---|---|---|\n| `store.meta` | 1 | 别的 | 原因 |\n";
    let _ = parse_kernel_line_doc(bad_doc);
}

#[test]
#[should_panic(expected = "为什么还在")]
fn doc_parser_rejects_empty_reason() {
    let bad_doc = "| 用到的 | 几处 | 哪一类 | 为什么还在 |\n|---|---|---|---|\n| `store.meta` | 1 | 记号 |  |\n";
    let _ = parse_kernel_line_doc(bad_doc);
}

#[test]
fn scanner_detects_direct_kernel_file_paths_and_ignores_cli_db() {
    let meta = load_kernel_meta(&repo_root());
    let sample = r#"
        // dir.join("state.db"); dir.join("queue.lock"); dir.join("refresh.lock");
        fn cli_only(dir: &Path) {
            let _ = dir.join("cli").join("state.db");
            let _ = dir.join("cli/state.db");
            let _ = "把 state.db.format1 拷回 state.db，再换回旧版程序。";
            let _ = "将抄入 cli/state.db（跳过已有键）";
        }
        fn kernel_paths(dir: &Path, common: &Path) {
            let _ = dir.join("state.db");
            let _ = common.join("aigit").join("state.db");
            let _ = ".git/aigit/state.db";
            let _ = dir.join("queue.lock");
            let _ = format!("{}/queue.lock", dir.display());
            let _ = dir.join("refresh.lock");
        }
        #[cfg(test)]
        mod tests {
            fn fake(dir: &Path) {
                let _ = dir.join("state.db");
                let _ = dir.join("queue.lock");
                let _ = dir.join("refresh.lock");
            }
        }
    "#;
    let parsed = vec![(
        "crates/aigit/src/sample.rs".to_string(),
        vec!["crate".into(), "sample".into()],
        tokenize_prod(sample),
    )];
    let report = scan_parsed_files(&meta, &parsed);
    assert_eq!(
        report.kernel_paths,
        BTreeMap::from([
            (
                ("crates/aigit/src/sample.rs".into(), "queue.lock".into()),
                2
            ),
            (
                ("crates/aigit/src/sample.rs".into(), "refresh.lock".into()),
                1,
            ),
            (("crates/aigit/src/sample.rs".into(), "state.db".into()), 3),
        ])
    );

    // Monotonic cap allows equal or fewer occurrences and rejects any increase or new file.
    let cap = &[
        ("crates/aigit/src/sample.rs", "queue.lock", 2),
        ("crates/aigit/src/sample.rs", "refresh.lock", 2),
        ("crates/aigit/src/sample.rs", "state.db", 3),
    ];
    assert!(check_kernel_paths(&report.kernel_paths, cap).is_empty());
    let tighter = &[
        ("crates/aigit/src/sample.rs", "queue.lock", 1),
        ("crates/aigit/src/sample.rs", "state.db", 3),
    ];
    let errs = check_kernel_paths(&report.kernel_paths, tighter);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(errs[0].contains("queue.lock") && errs[1].contains("refresh.lock"));
}
