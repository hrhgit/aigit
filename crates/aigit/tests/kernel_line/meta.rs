//! Extract public `Store` members and `aigit-core` root re-exports directly
//! from `crates/aigit-core/src`.

use crate::source_scan::{Tok, collect_rs_files, parse_use_tree, tokenize_prod};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(crate) const EXCLUDED_MODS: &[&str] = &["git", "platform", "error", "trailers", "names"];

pub(crate) struct KernelMeta {
    pub(crate) store_members: BTreeSet<String>,
    pub(crate) root_reexports: BTreeMap<String, Vec<String>>,
}

pub(crate) fn load_kernel_meta(root: &Path) -> KernelMeta {
    let core_src = root.join("crates/aigit-core/src");
    let store_mod = fs::read_to_string(core_src.join("store/mod.rs")).expect("read store/mod.rs");
    let mut store_members = extract_pub_struct_fields(&tokenize_prod(&store_mod), "Store");

    let mut core_files = Vec::new();
    collect_rs_files(&core_src, &mut core_files);
    for path in core_files {
        let src =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        extract_impl_pub_fns(&tokenize_prod(&src), "Store", &mut store_members);
    }
    store_members.remove("git");

    let lib_src = fs::read_to_string(core_src.join("lib.rs")).expect("read aigit-core lib.rs");
    let root_reexports = extract_root_reexports(&tokenize_prod(&lib_src));
    KernelMeta {
        store_members,
        root_reexports,
    }
}

pub(crate) fn canonicalize_core_path(meta: &KernelMeta, path: &[String]) -> Option<String> {
    let first = path.first()?;
    let expanded: Vec<String> = if let Some(target) = meta.root_reexports.get(first) {
        if EXCLUDED_MODS.contains(&first.as_str())
            || target.iter().any(|s| EXCLUDED_MODS.contains(&s.as_str()))
        {
            return None;
        }
        let mut full = target.clone();
        full.extend_from_slice(&path[1..]);
        full
    } else {
        path.to_vec()
    };
    if EXCLUDED_MODS.contains(&expanded[0].as_str()) {
        return None;
    }
    (expanded.len() >= 2).then(|| format!("{}::{}", expanded[0], expanded[1]))
}

pub(crate) fn extract_pub_struct_fields(t: &[Tok], struct_name: &str) -> BTreeSet<String> {
    let mut fields = BTreeSet::new();
    let mut i = 0;
    while i + 3 < t.len() {
        if t[i] == Tok::Ident("pub".into())
            && t[i + 1] == Tok::Ident("struct".into())
            && t[i + 2] == Tok::Ident(struct_name.into())
            && t[i + 3] == Tok::Punct('{')
        {
            let mut j = i + 4;
            let mut depth = 1usize;
            while j < t.len() && depth > 0 {
                match &t[j] {
                    Tok::Punct('{') => depth += 1,
                    Tok::Punct('}') => depth -= 1,
                    Tok::Ident(kw) if depth == 1 && kw == "pub" => {
                        if let (Some(Tok::Ident(field)), Some(Tok::Punct(':'))) =
                            (t.get(j + 1), t.get(j + 2))
                        {
                            fields.insert(field.clone());
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    fields
}

pub(crate) fn extract_impl_pub_fns(t: &[Tok], type_name: &str, out: &mut BTreeSet<String>) {
    let mut i = 0;
    while i + 2 < t.len() {
        if t[i] == Tok::Ident("impl".into()) {
            let mut j = i + 1;
            while j + 2 < t.len()
                && matches!(t[j], Tok::Ident(_))
                && t[j + 1] == Tok::Punct(':')
                && t[j + 2] == Tok::Punct(':')
            {
                j += 3;
            }
            if j + 1 < t.len()
                && t[j] == Tok::Ident(type_name.into())
                && t[j + 1] == Tok::Punct('{')
            {
                j += 2;
                let mut depth = 1usize;
                while j < t.len() && depth > 0 {
                    match &t[j] {
                        Tok::Punct('{') => depth += 1,
                        Tok::Punct('}') => depth -= 1,
                        Tok::Ident(kw) if depth == 1 && kw == "pub" => {
                            if t.get(j + 1) == Some(&Tok::Ident("fn".into()))
                                && let Some(Tok::Ident(name)) = t.get(j + 2)
                            {
                                out.insert(name.clone());
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

fn extract_root_reexports(t: &[Tok]) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i + 1 < t.len() {
        if t[i] == Tok::Ident("pub".into()) && t[i + 1] == Tok::Ident("use".into()) {
            let mut j = i + 2;
            if j + 1 < t.len() && t[j] == Tok::Punct(':') && t[j + 1] == Tok::Punct(':') {
                j += 2;
            }
            let mut leaves = Vec::new();
            j = parse_use_tree(t, j, &[], &mut leaves);
            for leaf in leaves {
                map.insert(leaf.alias, leaf.path);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    map
}
