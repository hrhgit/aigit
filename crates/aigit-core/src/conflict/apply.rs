//! Applying a precomputed conflict diff sparsely inside SQLite's write lock (#21).
use super::announce;
use crate::error::Result;
use crate::merges::MergeBatch;
use crate::publish::latest_open;
use crate::store::{now, rows};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) struct Found {
    pub(super) a: String,
    pub(super) b: String, // empty: main
    pub(super) a_version: String,
    pub(super) b_version: String,
    pub(super) paths: Vec<String>,
}

/// Output of conflict computation outside SQLite's write lock, applied sparsely.
#[derive(Default)]
pub(super) struct Computed {
    pub(super) active: BTreeMap<(String, String), Found>,
    pub(super) evaluated_main: HashMap<String, String>,
    pub(super) evaluated_paths: HashMap<String, String>,
    pub(super) dirty_on_main: HashSet<String>,
    pub(super) skipped_pairs: HashSet<(String, String)>,
    pub(super) batch: MergeBatch,
}

type ExistingRow = (String, String, String, String, String);
type Open = HashMap<String, String>;

/// Writes what was worked out outside the write lock: new and changed
/// conflicts, then clears those that were checked again and are gone.
pub(super) fn apply_computed(
    db: &Connection,
    scopes: &[String],
    computed: &Computed,
) -> Result<()> {
    let current_open: Open = latest_open(db)?
        .into_iter()
        .map(|l| (l.change, l.version))
        .collect();
    let existing: Vec<ExistingRow> = if scopes.len() == 1 {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts WHERE a=?1 OR b=?1",
            [&scopes[0]],
        )?
    } else {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts",
            [],
        )?
    };
    write_active(db, computed, &current_open, &existing)?;
    clear_gone(db, scopes, computed, &current_open, &existing)
}

/// Inserts or updates the conflicts found, skipping rows that did not change
/// and those worked out from a version replaced since.
fn write_active(
    db: &Connection,
    computed: &Computed,
    current_open: &Open,
    existing: &[ExistingRow],
) -> Result<()> {
    let existing_map: HashMap<(&str, &str), (&str, &str, &str)> = existing
        .iter()
        .map(|(a, b, av, bv, p)| {
            (
                (a.as_str(), b.as_str()),
                (av.as_str(), bv.as_str(), p.as_str()),
            )
        })
        .collect();
    for f in computed.active.values() {
        if current_open.get(&f.a).map(String::as_str) != Some(f.a_version.as_str())
            || (!f.b.is_empty()
                && current_open.get(&f.b).map(String::as_str) != Some(f.b_version.as_str()))
        {
            continue; // computed from a version that has been replaced since
        }
        let paths = serde_json::to_string(&f.paths)?;
        match existing_map.get(&(f.a.as_str(), f.b.as_str())) {
            None => {
                db.prepare_cached(
                    "INSERT INTO conflicts(a, b, a_version, b_version, paths, since)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![
                    f.a,
                    f.b,
                    f.a_version,
                    f.b_version,
                    paths,
                    now()
                ])?;
                announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
            }
            Some(&(old_av, old_bv, old_paths)) => {
                if old_av != f.a_version || old_bv != f.b_version || old_paths != paths {
                    db.prepare_cached(
                        "UPDATE conflicts SET a_version=?3, b_version=?4, paths=?5
                         WHERE a=?1 AND b=?2",
                    )?
                    .execute(params![
                        f.a,
                        f.b,
                        f.a_version,
                        f.b_version,
                        paths
                    ])?;
                    if old_paths != paths {
                        announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Deletes conflicts that were checked again in scope and no longer hold,
/// and those of a change no longer open.
fn clear_gone(
    db: &Connection,
    scopes: &[String],
    computed: &Computed,
    current_open: &Open,
    existing: &[ExistingRow],
) -> Result<()> {
    let scope_set: Option<HashSet<&str>> =
        (!scopes.is_empty()).then(|| scopes.iter().map(String::as_str).collect());
    let in_scope = |id: &str| scope_set.as_ref().is_none_or(|s| s.contains(id));
    let still = |map: &HashMap<String, String>, id: &str| -> bool {
        current_open
            .get(id)
            .is_some_and(|cur| map.get(id) == Some(cur))
    };
    for (a, b, _, _, _) in existing {
        let closed =
            !current_open.contains_key(a) || (!b.is_empty() && !current_open.contains_key(b));
        if closed {
            db.prepare_cached("DELETE FROM conflicts WHERE a=?1 AND b=?2")?
                .execute([a, b])?;
            announce(db, "conflict_cleared", a, b, &[])?;
            continue;
        }
        let key = (a.clone(), b.clone());
        if computed.active.contains_key(&key) || computed.skipped_pairs.contains(&key) {
            continue;
        }
        let clear = if b.is_empty() {
            in_scope(a) && still(&computed.evaluated_main, a)
        } else if in_scope(a) || in_scope(b) {
            let a_dirty = computed.dirty_on_main.contains(a)
                && still(&computed.evaluated_paths, a)
                && current_open.contains_key(b);
            let b_dirty = computed.dirty_on_main.contains(b)
                && still(&computed.evaluated_paths, b)
                && current_open.contains_key(a);
            a_dirty
                || b_dirty
                || (still(&computed.evaluated_paths, a) && still(&computed.evaluated_paths, b))
        } else {
            false
        };
        if clear {
            db.prepare_cached("DELETE FROM conflicts WHERE a=?1 AND b=?2")?
                .execute([a, b])?;
            announce(db, "conflict_cleared", a, b, &[])?;
        }
    }
    Ok(())
}
