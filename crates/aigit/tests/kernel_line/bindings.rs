//! Enforce that `Store`, `&Store`, and `&mut Store` parameters and `let`
//! bindings in `crates/aigit/src` are named `store`, so `store.<member>`
//! scanning stays accurate.

use crate::scan::FileImports;
use crate::source_scan::Tok;
use std::collections::BTreeSet;

pub(crate) fn find_non_store_bindings(t: &[Tok], imports: &FileImports) -> Vec<String> {
    let mut store_aliases: BTreeSet<String> = imports
        .item_imports
        .iter()
        .filter(|(_, v)| v.as_str() == "store::Store")
        .map(|(k, _)| k.clone())
        .collect();
    store_aliases.insert("Store".to_string());

    let mut bad = Vec::new();
    for i in 0..t.len() {
        if imports.use_spans.contains(&i) {
            continue;
        }
        if t[i] == Tok::Punct(':')
            && (i == 0 || t[i - 1] != Tok::Punct(':'))
            && t.get(i + 1) != Some(&Tok::Punct(':'))
            && i > 0
            && let Tok::Ident(name) = &t[i - 1]
            && name != "store"
            && name != "_"
            && matches_store_type(t, i + 1, imports, &store_aliases)
        {
            bad.push(name.clone());
        }
        if t[i] == Tok::Ident("let".into())
            && let Some(name) = match_let_store_ctor(t, i, imports, &store_aliases)
            && name != "store"
            && name != "_"
        {
            bad.push(name);
        }
    }
    bad
}

fn matches_store_type(
    t: &[Tok],
    mut j: usize,
    imports: &FileImports,
    store_aliases: &BTreeSet<String>,
) -> bool {
    if t.get(j) == Some(&Tok::Punct('&')) {
        j += 1;
        if t.get(j) == Some(&Tok::Ident("mut".into())) {
            j += 1;
        } else if matches!(t.get(j), Some(Tok::Ident(_)))
            && (t.get(j + 1) == Some(&Tok::Ident("mut".into()))
                || matches_store_path(t, j + 1, imports, store_aliases).is_some())
        {
            j += 1; // lifetime identifier (leading `'` stripped by tokenizer)
            if t.get(j) == Some(&Tok::Ident("mut".into())) {
                j += 1;
            }
        }
    }
    matches_store_path(t, j, imports, store_aliases)
        .is_some_and(|after| t.get(after) != Some(&Tok::Punct(':')))
}

fn matches_store_path(
    t: &[Tok],
    mut j: usize,
    imports: &FileImports,
    store_aliases: &BTreeSet<String>,
) -> Option<usize> {
    if t.get(j) == Some(&Tok::Punct(':')) && t.get(j + 1) == Some(&Tok::Punct(':')) {
        j += 2;
    }
    let mut qualified = false;
    if let Some(Tok::Ident(id)) = t.get(j)
        && imports.crate_aliases.contains(id)
        && t.get(j + 1) == Some(&Tok::Punct(':'))
        && t.get(j + 2) == Some(&Tok::Punct(':'))
    {
        j += 3;
        qualified = true;
    }
    if let Some(Tok::Ident(id)) = t.get(j)
        && (id == "store" || imports.mod_imports.get(id).map(String::as_str) == Some("store"))
        && t.get(j + 1) == Some(&Tok::Punct(':'))
        && t.get(j + 2) == Some(&Tok::Punct(':'))
    {
        j += 3;
        qualified = true;
    }
    let Some(Tok::Ident(id)) = t.get(j) else {
        return None;
    };
    let ok = if qualified {
        id == "Store"
    } else {
        store_aliases.contains(id)
    };
    ok.then_some(j + 1)
}

fn match_let_store_ctor(
    t: &[Tok],
    i: usize,
    imports: &FileImports,
    store_aliases: &BTreeSet<String>,
) -> Option<String> {
    let mut j = i + 1;
    let name = if matches!(t.get(j), Some(Tok::Ident(w)) if w == "Ok" || w == "Some")
        && t.get(j + 1) == Some(&Tok::Punct('('))
    {
        j += 2;
        if t.get(j) == Some(&Tok::Ident("mut".into())) {
            j += 1;
        }
        let Tok::Ident(n) = t.get(j)? else {
            return None;
        };
        j += 1;
        if t.get(j) != Some(&Tok::Punct(')')) {
            return None;
        }
        j += 1;
        n.clone()
    } else {
        if t.get(j) == Some(&Tok::Ident("mut".into())) {
            j += 1;
        }
        let Tok::Ident(n) = t.get(j)? else {
            return None;
        };
        j += 1;
        n.clone()
    };
    if t.get(j) != Some(&Tok::Punct('=')) {
        return None;
    }
    j += 1;
    if t.get(j) == Some(&Tok::Punct('&')) {
        j += 1;
    }
    let after = matches_store_path(t, j, imports, store_aliases)?;
    if t.get(after) == Some(&Tok::Punct(':'))
        && t.get(after + 1) == Some(&Tok::Punct(':'))
        && let Some(Tok::Ident(ctor)) = t.get(after + 2)
        && matches!(ctor.as_str(), "open" | "open_with" | "discover" | "init")
        && t.get(after + 3) == Some(&Tok::Punct('('))
    {
        return Some(name);
    }
    None
}
