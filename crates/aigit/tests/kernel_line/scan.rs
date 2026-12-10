//! Resolve CLI `use` imports (including intra-crate `pub use` re-exports) and
//! count every direct `store.<member>` access and `<module>::<item>` reference.

use crate::bindings::find_non_store_bindings;
use crate::meta::{EXCLUDED_MODS, KernelMeta, canonicalize_core_path};
use crate::source_scan::{
    Tok, UseLeaf, collect_rs_files, is_pub_before_use, parse_use_tree, tokenize_prod,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportTarget {
    Crate,
    Mod(String),
    Item(String),
}

pub(crate) struct FileImports {
    pub(crate) use_spans: BTreeSet<usize>,
    pub(crate) crate_aliases: BTreeSet<String>,
    pub(crate) mod_imports: BTreeMap<String, String>,
    pub(crate) item_imports: BTreeMap<String, String>,
}

pub(crate) type CrateReexports = BTreeMap<(Vec<String>, String), ImportTarget>;

pub(crate) struct ScanReport {
    pub(crate) counts: BTreeMap<String, usize>,
    pub(crate) non_store_bindings: Vec<(String, String)>,
    /// Files that import or reference `aigit_core::store` / `Store` / `store.<member>`.
    pub(crate) store_files: BTreeSet<String>,
    /// Direct path references to kernel data files (`state.db`, `queue.lock`, `refresh.lock`).
    pub(crate) kernel_paths: BTreeMap<(String, String), usize>,
}

fn resolve_use_leaf(
    meta: &KernelMeta,
    mod_path: &[String],
    mod_imports: &BTreeMap<String, String>,
    reexports: &CrateReexports,
    leaf: &UseLeaf,
) -> Option<ImportTarget> {
    let first = leaf.path.first()?.as_str();
    if first == "aigit_core" {
        let rest = &leaf.path[1..];
        if rest.is_empty() {
            return Some(ImportTarget::Crate);
        }
        if rest.len() == 1 {
            if meta.root_reexports.contains_key(&rest[0]) {
                return canonicalize_core_path(meta, rest).map(ImportTarget::Item);
            }
            return (!EXCLUDED_MODS.contains(&rest[0].as_str()))
                .then(|| ImportTarget::Mod(rest[0].clone()));
        }
        return canonicalize_core_path(meta, rest).map(ImportTarget::Item);
    }
    if let Some(core_mod) = mod_imports.get(first)
        && leaf.path.len() >= 2
    {
        return Some(ImportTarget::Item(format!("{core_mod}::{}", leaf.path[1])));
    }
    if matches!(first, "crate" | "super" | "self") {
        let resolved = resolve_relative_mod_path(mod_path, &leaf.path);
        if resolved.len() >= 2 {
            let parent = resolved[..resolved.len() - 1].to_vec();
            let name = resolved.last().unwrap().clone();
            return reexports.get(&(parent, name)).cloned();
        }
    }
    None
}

fn resolve_relative_mod_path(mod_path: &[String], path: &[String]) -> Vec<String> {
    let mut cur = mod_path.to_vec();
    let mut idx = 0;
    match path.first().map(String::as_str) {
        Some("crate") => {
            cur = vec!["crate".to_string()];
            idx = 1;
        }
        Some("self") => idx = 1,
        _ => {}
    }
    while idx < path.len() && path[idx] == "super" {
        if cur.len() > 1 {
            cur.pop();
        }
        idx += 1;
    }
    cur.extend_from_slice(&path[idx..]);
    cur
}

pub(crate) fn collect_file_imports(
    meta: &KernelMeta,
    mod_path: &[String],
    t: &[Tok],
    reexports: &CrateReexports,
    mut out_reexports: Option<&mut CrateReexports>,
) -> FileImports {
    let mut use_spans = BTreeSet::new();
    let mut crate_aliases = BTreeSet::from(["aigit_core".to_string()]);
    let mut mod_imports = BTreeMap::new();
    let mut item_imports = BTreeMap::new();

    let mut i = 0;
    while i < t.len() {
        if t[i] == Tok::Ident("use".into()) {
            let start = i;
            let is_pub = is_pub_before_use(t, i);
            let mut j = i + 1;
            if j + 1 < t.len() && t[j] == Tok::Punct(':') && t[j + 1] == Tok::Punct(':') {
                j += 2;
            }
            let mut leaves = Vec::new();
            let mut end = parse_use_tree(t, j, &[], &mut leaves);
            while end < t.len() && t[end] != Tok::Punct(';') {
                end += 1;
            }
            for k in start..=end.min(t.len().saturating_sub(1)) {
                use_spans.insert(k);
            }
            for leaf in &leaves {
                if let Some(target) =
                    resolve_use_leaf(meta, mod_path, &mod_imports, reexports, leaf)
                {
                    if is_pub && let Some(re) = out_reexports.as_deref_mut() {
                        re.insert((mod_path.to_vec(), leaf.alias.clone()), target.clone());
                    }
                    match target {
                        ImportTarget::Crate => {
                            crate_aliases.insert(leaf.alias.clone());
                        }
                        ImportTarget::Mod(m) => {
                            mod_imports.insert(leaf.alias.clone(), m);
                        }
                        ImportTarget::Item(item) => {
                            item_imports.insert(leaf.alias.clone(), item);
                        }
                    }
                }
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
    FileImports {
        use_spans,
        crate_aliases,
        mod_imports,
        item_imports,
    }
}

pub(crate) fn scan_tokens(
    meta: &KernelMeta,
    t: &[Tok],
    imports: &FileImports,
    counts: &mut BTreeMap<String, usize>,
) {
    let mut scopes: Vec<BTreeSet<String>> = vec![BTreeSet::new()];
    let mut pending_lets: Vec<(usize, String)> = Vec::new();
    let mut pending_block: BTreeSet<String> = BTreeSet::new();

    let mut i = 0;
    while i < t.len() {
        if imports.use_spans.contains(&i) {
            i += 1;
            continue;
        }
        if t[i] == Tok::Punct('{') {
            if let Some(after) = try_struct_match_pattern(t, i, &mut pending_block) {
                i = after;
                continue;
            }
            scopes.push(std::mem::take(&mut pending_block));
            i += 1;
            continue;
        }
        if t[i] == Tok::Punct('}') {
            if scopes.len() > 1 {
                scopes.pop();
            }
            pending_lets.retain(|(d, _)| *d <= scopes.len());
            i += 1;
            continue;
        }
        if t[i] == Tok::Punct(';') {
            let depth = scopes.len();
            let mut remain = Vec::new();
            for (d, name) in pending_lets.drain(..) {
                if d == depth {
                    scopes.last_mut().unwrap().insert(name);
                } else {
                    remain.push((d, name));
                }
            }
            pending_lets = remain;
            i += 1;
            continue;
        }
        if let Some(after) = try_let_binding(t, i, scopes.len(), &mut pending_lets) {
            i = after;
            continue;
        }
        if let Some(after) = try_store_member(meta, t, i, counts) {
            i = after;
            continue;
        }
        if let Some(after) = try_core_path(meta, t, i, imports, &scopes, counts) {
            i = after;
            continue;
        }
        i += 1;
    }
}

fn try_struct_match_pattern(
    t: &[Tok],
    i: usize,
    pending_block: &mut BTreeSet<String>,
) -> Option<usize> {
    let prev_upper = i > 0
        && matches!(&t[i - 1], Tok::Ident(id) if id.bytes().next().is_some_and(|b| b.is_ascii_uppercase()));
    if !prev_upper {
        return None;
    }
    let mut j = i + 1;
    let mut depth = 1usize;
    let mut has_semi = false;
    while j < t.len() && depth > 0 {
        match t[j] {
            Tok::Punct('{') => depth += 1,
            Tok::Punct('}') => depth -= 1,
            Tok::Punct(';') => has_semi = true,
            _ => {}
        }
        j += 1;
    }
    if has_semi || j + 1 >= t.len() || t[j] != Tok::Punct('=') || t[j + 1] != Tok::Punct('>') {
        return None;
    }
    if t.get(j + 2) == Some(&Tok::Punct('{')) {
        for k in (i + 1)..j.saturating_sub(1) {
            if let Tok::Ident(id) = &t[k]
                && id.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
                && t.get(k + 1) != Some(&Tok::Punct(':'))
            {
                pending_block.insert(id.clone());
            }
        }
    }
    Some(j)
}

fn try_let_binding(
    t: &[Tok],
    i: usize,
    depth: usize,
    pending_lets: &mut Vec<(usize, String)>,
) -> Option<usize> {
    if t[i] != Tok::Ident("let".into()) {
        return None;
    }
    let mut j = i + 1;
    if t.get(j) == Some(&Tok::Ident("mut".into())) {
        j += 1;
    }
    let Some(Tok::Ident(name)) = t.get(j) else {
        return None;
    };
    if !name.bytes().next().is_some_and(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if matches!(t.get(j + 1), Some(Tok::Punct('=') | Tok::Punct(':'))) {
        pending_lets.push((depth, name.clone()));
        return Some(j + 1);
    }
    None
}

fn try_store_member(
    meta: &KernelMeta,
    t: &[Tok],
    i: usize,
    counts: &mut BTreeMap<String, usize>,
) -> Option<usize> {
    if t[i] != Tok::Ident("store".into()) || t.get(i + 1) != Some(&Tok::Punct('.')) {
        return None;
    }
    if i >= 2 && t[i - 1] == Tok::Punct(':') && t[i - 2] == Tok::Punct(':') {
        return None;
    }
    let Some(Tok::Ident(member)) = t.get(i + 2) else {
        return None;
    };
    if meta.store_members.contains(member) {
        *counts.entry(format!("store.{member}")).or_insert(0) += 1;
        return Some(i + 3);
    }
    None
}

fn try_core_path(
    meta: &KernelMeta,
    t: &[Tok],
    i: usize,
    imports: &FileImports,
    scopes: &[BTreeSet<String>],
    counts: &mut BTreeMap<String, usize>,
) -> Option<usize> {
    let Tok::Ident(ident) = &t[i] else {
        return None;
    };
    if imports.crate_aliases.contains(ident)
        && t.get(i + 1) == Some(&Tok::Punct(':'))
        && t.get(i + 2) == Some(&Tok::Punct(':'))
    {
        let mut segs = Vec::new();
        let mut j = i + 3;
        while let Some(Tok::Ident(seg)) = t.get(j) {
            segs.push(seg.clone());
            j += 1;
            if t.get(j) == Some(&Tok::Punct(':')) && t.get(j + 1) == Some(&Tok::Punct(':')) {
                j += 2;
            } else {
                break;
            }
        }
        if let Some(canon) = canonicalize_core_path(meta, &segs) {
            *counts.entry(canon).or_insert(0) += 1;
        }
        return Some(j);
    }
    let prev_dot = i > 0 && t[i - 1] == Tok::Punct('.');
    let prev_colons = i >= 2 && t[i - 1] == Tok::Punct(':') && t[i - 2] == Tok::Punct(':');
    let prev_decl = i > 0
        && matches!(
            &t[i - 1],
            Tok::Ident(kw)
                if matches!(
                    kw.as_str(),
                    "fn" | "struct" | "enum" | "trait" | "type" | "const" | "static" | "mod" | "union"
                )
        );
    let next_single_colon =
        t.get(i + 1) == Some(&Tok::Punct(':')) && t.get(i + 2) != Some(&Tok::Punct(':'));
    if prev_dot || prev_colons || prev_decl || next_single_colon {
        return None;
    }
    if let Some(core_mod) = imports.mod_imports.get(ident)
        && t.get(i + 1) == Some(&Tok::Punct(':'))
        && t.get(i + 2) == Some(&Tok::Punct(':'))
        && let Some(Tok::Ident(item)) = t.get(i + 3)
    {
        *counts.entry(format!("{core_mod}::{item}")).or_insert(0) += 1;
        return Some(skip_path_tail(t, i + 4));
    }
    if let Some(canon) = imports.item_imports.get(ident)
        && !scopes.iter().any(|s| s.contains(ident))
    {
        *counts.entry(canon.clone()).or_insert(0) += 1;
        return Some(skip_path_tail(t, i + 1));
    }
    None
}

fn skip_path_tail(t: &[Tok], mut j: usize) -> usize {
    while t.get(j) == Some(&Tok::Punct(':'))
        && t.get(j + 1) == Some(&Tok::Punct(':'))
        && matches!(t.get(j + 2), Some(Tok::Ident(_)))
    {
        j += 3;
    }
    j
}

const KERNEL_DATA_FILES: &[&str] = &["state.db", "queue.lock", "refresh.lock"];

fn preceded_by_cli_join(t: &[Tok], i: usize) -> bool {
    i >= 8
        && t[i - 1] == Tok::Punct('(')
        && t[i - 2] == Tok::Ident("join".into())
        && t[i - 3] == Tok::Punct('.')
        && t[i - 4] == Tok::Punct(')')
        && t[i - 5] == Tok::Str("cli".into())
        && t[i - 6] == Tok::Punct('(')
        && t[i - 7] == Tok::Ident("join".into())
        && t[i - 8] == Tok::Punct('.')
}

fn has_path_suffix(s: &str, name: &str) -> bool {
    s.strip_suffix(name)
        .is_some_and(|prefix| prefix.ends_with(['/', '\\']))
}

fn has_cli_state_db_suffix(s: &str) -> bool {
    matches!(s, "cli/state.db" | "cli\\state.db")
        || s.ends_with("/cli/state.db")
        || s.ends_with("\\cli\\state.db")
}

/// Detect direct references to kernel-owned data files (`state.db`,
/// `queue.lock`, `refresh.lock`), excluding CLI's own `cli/state.db`.
pub(crate) fn scan_kernel_paths(t: &[Tok], out: &mut BTreeMap<String, usize>) {
    for (i, tok) in t.iter().enumerate() {
        let Tok::Str(s) = tok else {
            continue;
        };
        for &name in KERNEL_DATA_FILES {
            let matched = if s == name {
                name != "state.db" || !preceded_by_cli_join(t, i)
            } else if has_path_suffix(s, name) {
                name != "state.db" || !has_cli_state_db_suffix(s)
            } else {
                false
            };
            if matched {
                *out.entry(name.to_string()).or_insert(0) += 1;
            }
        }
    }
}

pub(crate) fn scan_parsed_files(
    meta: &KernelMeta,
    parsed: &[(String, Vec<String>, Vec<Tok>)],
) -> ScanReport {
    let mut reexports = CrateReexports::new();
    for _ in 0..4 {
        let before = reexports.len();
        let snapshot = reexports.clone();
        for (_, mp, toks) in parsed {
            collect_file_imports(meta, mp, toks, &snapshot, Some(&mut reexports));
        }
        if reexports.len() == before {
            break;
        }
    }
    let mut counts = BTreeMap::new();
    let mut non_store_bindings = Vec::new();
    let mut store_files = BTreeSet::new();
    let mut kernel_paths = BTreeMap::new();
    for (rel, mp, toks) in parsed {
        let imports = collect_file_imports(meta, mp, toks, &reexports, None);
        let mut file_counts = BTreeMap::new();
        scan_tokens(meta, toks, &imports, &mut file_counts);
        let touches_store = imports.mod_imports.values().any(|m| m == "store")
            || imports
                .item_imports
                .values()
                .any(|item| item.starts_with("store::"))
            || file_counts
                .keys()
                .any(|k| k.starts_with("store::") || k.starts_with("store."));
        if touches_store {
            store_files.insert(rel.clone());
        }
        for (k, v) in file_counts {
            *counts.entry(k).or_insert(0) += v;
        }
        for name in find_non_store_bindings(toks, &imports) {
            non_store_bindings.push((rel.clone(), name));
        }
        let mut file_paths = BTreeMap::new();
        scan_kernel_paths(toks, &mut file_paths);
        for (name, count) in file_paths {
            *kernel_paths.entry((rel.clone(), name)).or_insert(0) += count;
        }
    }
    ScanReport {
        counts,
        non_store_bindings,
        store_files,
        kernel_paths,
    }
}

pub(crate) fn scan_cli_dir(root: &Path, meta: &KernelMeta) -> ScanReport {
    let cli_src = root.join("crates/aigit/src");
    let mut paths: Vec<PathBuf> = Vec::new();
    collect_rs_files(&cli_src, &mut paths);
    let parsed: Vec<(String, Vec<String>, Vec<Tok>)> = paths
        .into_iter()
        .map(|p| {
            let src =
                fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            (
                posix_rel(root, &p),
                file_mod_path(&cli_src, &p),
                tokenize_prod(&src),
            )
        })
        .collect();
    scan_parsed_files(meta, &parsed)
}

fn file_mod_path(src_root: &Path, full: &Path) -> Vec<String> {
    let rel = full.strip_prefix(src_root).expect("path inside src root");
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let mut out = vec!["crate".to_string()];
    let Some((last, parents)) = parts.split_last() else {
        return out;
    };
    out.extend_from_slice(parents);
    if last != "main.rs" && last != "lib.rs" && last != "mod.rs" {
        out.push(last.strip_suffix(".rs").unwrap_or(last).to_string());
    }
    out
}

fn posix_rel(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}
