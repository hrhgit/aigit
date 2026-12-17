//! Conflict refresh for the native index. The computation is outside the write lock.
use super::announce;
use super::native::{self, Found};
use crate::error::Result;
use crate::git::DiffEntry;
use crate::publish::latest_open;
use crate::store::{Store, test_pause};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub(crate) fn refresh(store: &Store, scope: Option<&str>) -> Result<()> {
    let _lock = store.take_lock_timeout("refresh.lock", Duration::ZERO)?;
    refresh_once(store, scope)
}

fn refresh_once(store: &Store, scope: Option<&str>) -> Result<()> {
    if std::env::var("AIGIT_TEST_ERRORPOINT").is_ok_and(|point| point == "conflict_refresh") {
        return crate::error::err("test_refresh", "测试用冲突重算错误");
    }
    let owed = native::generation(&store.db)?;
    let Some(main) = store.meta("last_main")? else {
        return Ok(());
    };
    let main_tree = store.git.tree_of(&main)?;
    let open = latest_open(&store.db)?;
    let wanted: HashSet<&str> = scope.into_iter().collect();
    let selected: Vec<_> = open
        .iter()
        .filter(|v| wanted.is_empty() || wanted.contains(v.change.as_str()))
        .collect();
    let mut desired: HashMap<(String, String), Found> = HashMap::new();
    let mut dirty_on_main = HashSet::new();
    for v in &selected {
        let base_tree = store.git.tree_of(&v.base)?;
        let merged = if independent(store, &base_tree, &v.tree, &main_tree)? {
            crate::git::Merge {
                tree: main_tree.clone(),
                conflicts: Vec::new(),
            }
        } else {
            store.merge_with_known_tree(&base_tree, &v.tree, &main_tree, None)?
        };
        if !merged.clean() {
            dirty_on_main.insert(v.change.clone());
            desired.insert(
                (v.change.clone(), String::new()),
                Found {
                    a: v.change.clone(),
                    b: String::new(),
                    a_version: v.version.clone(),
                    b_version: main.clone(),
                    paths: merged.conflicts,
                },
            );
        }
    }
    let all: Vec<_> = open.iter().collect();
    let wanted_ref = &wanted;
    let pairs = all
        .iter()
        .enumerate()
        .flat_map(|(i, a)| {
            all.iter()
                .skip(i + 1)
                .filter(move |b| {
                    wanted_ref.is_empty()
                        || wanted_ref.contains(a.change.as_str())
                        || wanted_ref.contains(b.change.as_str())
                })
                .map(move |b| (*a, *b))
        })
        .collect::<Vec<_>>();
    for (a, b) in pairs {
        if a.base == b.base {
            let common_base = store.git.tree_of(&a.base)?;
            if independent(store, &common_base, &a.tree, &b.tree)? {
                continue;
            }
        }
        let a_base = store.git.tree_of(&a.base)?;
        let b_base = store.git.tree_of(&b.base)?;
        let a_landed = if a_base == main_tree {
            Some(a.tree.clone())
        } else {
            let merged = store.merge_with_known_tree(&a_base, &a.tree, &main_tree, None)?;
            merged.clean().then_some(merged.tree)
        };
        let b_landed = if b_base == main_tree {
            Some(b.tree.clone())
        } else {
            let merged = store.merge_with_known_tree(&b_base, &b.tree, &main_tree, None)?;
            merged.clean().then_some(merged.tree)
        };
        let Some((a_landed, b_landed)) = a_landed.zip(b_landed) else {
            continue;
        };
        let merged = if independent(store, &main_tree, &a_landed, &b_landed)? {
            crate::git::Merge {
                tree: a_landed,
                conflicts: Vec::new(),
            }
        } else {
            store.merge_with_known_tree(&main_tree, &a_landed, &b_landed, None)?
        };
        if !merged.clean() {
            let (x, y) = if a.change < b.change { (a, b) } else { (b, a) };
            if dirty_on_main.contains(&x.change) || dirty_on_main.contains(&y.change) {
                continue;
            }
            desired.insert(
                (x.change.clone(), y.change.clone()),
                Found {
                    a: x.change.clone(),
                    b: y.change.clone(),
                    a_version: x.version.clone(),
                    b_version: y.version.clone(),
                    paths: merged.conflicts,
                },
            );
        }
    }
    test_pause("refresh_before_write");
    store.write(|db| {
        let scope_list: Vec<String> = scope.map(|s| vec![s.to_owned()]).unwrap_or_default();
        let existing = native::existing(db, &scope_list)?;
        let existing_set: HashSet<(String, String)> = existing
            .iter()
            .map(|(a, b, _, _, _)| (a.clone(), b.clone()))
            .collect();
        for (a, b, _, _, _) in existing {
            if !desired.contains_key(&(a.clone(), b.clone())) {
                native::remove(db, &a, &b)?;
                announce(db, "conflict_cleared", &a, &b, &[])?;
            }
        }
        for f in desired.values() {
            let insert = !existing_set.contains(&(f.a.clone(), f.b.clone()));
            let paths = serde_json::to_string(&f.paths)?;
            native::save(db, f, &paths, insert)?;
            if insert {
                announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
            }
        }
        native::consume(
            db,
            owed,
            scope.map(|s| vec![s.to_owned()]).as_deref().unwrap_or(&[]),
        )?;
        Ok(())
    })?;
    Ok(())
}

/// A disjoint tree diff is clean by construction. Avoid starting git for the
/// common scoped-refresh case where main and a change touch separate paths.
/// Attribute files stay conservative because they can alter merge drivers.
fn independent(store: &Store, base: &str, ours: &str, theirs: &str) -> Result<bool> {
    let left = store.diff(base, ours)?;
    let right = store.diff(base, theirs)?;
    Ok(!left
        .iter()
        .any(|a| right.iter().any(|b| paths_overlap(a, b)))
        && !directory_rename_overlap(&left, &right)
        && !directory_rename_overlap(&right, &left))
}

fn paths_overlap(a: &DiffEntry, b: &DiffEntry) -> bool {
    let prefix =
        |x: &str, y: &str| x == y || y.strip_prefix(x).is_some_and(|rest| rest.starts_with('/'));
    prefix(&a.path, &b.path) || prefix(&b.path, &a.path)
}

fn directory_rename_overlap(left: &[DiffEntry], right: &[DiffEntry]) -> bool {
    let deleted: Vec<&str> = left
        .iter()
        .filter(|e| e.kind == crate::git::DiffKind::Deleted)
        .map(|e| e.path.as_str())
        .collect();
    let added: Vec<&str> = right
        .iter()
        .filter(|e| e.kind == crate::git::DiffKind::Added)
        .map(|e| e.path.as_str())
        .collect();
    if deleted.len() < 2 {
        return false;
    }
    deleted.iter().any(|path| {
        let Some(dir) = path.rsplit_once('/').map(|(d, _)| d) else {
            return false;
        };
        added.iter().any(|other| {
            other == path
                || other
                    .strip_prefix(dir)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    })
}

pub(crate) fn catch_up(store: &Store) -> Result<bool> {
    if !native::pending(&store.db)?.is_empty() {
        refresh(store, None)?;
    }
    Ok(true)
}
