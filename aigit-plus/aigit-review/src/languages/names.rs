//! Use graph call sites to exclude local callbacks. Only ambiguous free calls
//! need a module qualifier. Calls with common built-in names do not imply links.
use super::Grammar;
use crate::facts::Function;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn module(path: &str) -> &str {
    let p = Path::new(path);
    match p.file_stem().and_then(|s| s.to_str()) {
        Some("mod" | "__init__" | "index") => p
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or("mod"),
        Some(v) => v,
        None => path,
    }
}

fn qualify_one(f: &mut Function, names: &BTreeMap<String, BTreeSet<String>>) {
    for chain in &mut f.chains {
        for (mut key, lines) in std::mem::take(chain) {
            let name = key.trim_start_matches('!');
            if !name.starts_with('.') && name.ends_with("()") {
                let mut parts = name.rsplit("::");
                let short = parts.next().unwrap();
                // Graph omits calls through local parameters and closure bindings.
                let bare = short.trim_end_matches("()");
                if !f.calls.iter().any(|(call, used)| {
                    !call.method
                        && call.name == bare
                        && lines
                            .iter()
                            .any(|t| used.range(t.span.0..=t.span.1).next().is_some())
                }) {
                    continue;
                }
                let prefix = if names
                    .get(short)
                    .is_some_and(|locations| locations.len() > 1)
                {
                    format!("{}::", parts.next().unwrap_or_else(|| module(&f.path)))
                } else {
                    String::new()
                };
                key = format!(
                    "{}{prefix}{short}",
                    if key.starts_with('!') { "!" } else { "" }
                );
            }
            chain.entry(key).or_default().extend(lines);
        }
    }
}

pub fn qualify(grammar: &dyn Grammar, functions: &mut [Function]) {
    let mut names = BTreeMap::<String, BTreeSet<String>>::new();
    for f in functions.iter().filter(|f| !f.method) {
        names
            .entry(format!("{}()", f.symbol))
            .or_default()
            .insert(module(&f.path).to_owned());
    }
    for f in functions {
        qualify_one(f, &names);
        f.calls.retain(|call, _| !grammar.generic(&call.name));
        if let Some(old) = &mut f.previous {
            qualify_one(old, &names);
        }
    }
}
