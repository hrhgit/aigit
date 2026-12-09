//! The kernel's single merge, remembered. Three trees give the same answer
//! as long as the rules files are merged by are the same: the `merge.*`
//! configuration (a merge driver, `merge.default`) and the repository's
//! `info/attributes`. The `.gitattributes` that counts is in the tree merged
//! in, so it is part of the three trees already (`git/merge.rs`).
use crate::error::Result;
use crate::git::{DiffEntry, DiffKind, Merge, is_id};
use crate::publish::VersionSnap;
use crate::store::{Store, fnv, mark_stale, meta_get, meta_set, now, row, test_pause};
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Where the rules the remembered merges were made under are noted (`meta`).
const RULES: &str = "merge_rules";

/// Newly computed merges buffered during a conflict refresh so they can be
/// flushed in a single SQLite write transaction instead of N*(N-1)/2 autocommit writes.
#[derive(Default)]
pub(crate) struct MergeBatch {
    seen: HashMap<(String, String, String, String), Merge>,
    pending: Vec<(String, String, String, String, Merge)>,
}

impl MergeBatch {
    pub(crate) fn flush(&self, db: &Connection) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut stmt = db.prepare_cached(
            "INSERT OR IGNORE INTO merges(rules, base, ours, theirs, tree, conflicts, time)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
             WHERE EXISTS (SELECT 1 FROM meta WHERE key='merge_rules' AND value=?1)",
        )?;
        let ts = now();
        for (mark, base, ours, theirs, merged) in &self.pending {
            stmt.execute(params![
                mark,
                base,
                ours,
                theirs,
                merged.tree,
                serde_json::to_string(&merged.conflicts)?,
                ts
            ])?;
        }
        Ok(())
    }
}

impl Store {
    /// Stable 16-hex fingerprint of the active merge rules (`merge.*`,
    /// `diff.renames`/`diff.renameLimit`/`diff.algorithm`, `core.autocrlf`/`core.eol`,
    /// `info/attributes`, and global attributes), identical under `gix` and `git` CLI.
    pub fn merge_rules_fingerprint(&self) -> Result<String> {
        let rules = self.git.merge_rules(true)?.unwrap_or_default();
        Ok(format!("{:016x}", fnv(rules.as_bytes())))
    }

    /// Active merge-rules fingerprint, syncing `meta.merge_rules` and catching
    /// up stale conflicts when rules changed since the last check (e.g. under
    /// `AIGIT_NO_LIB=1`, `includeIf`, or `worktreeConfig` where `reconcile`'s
    /// `same_rules(false)` skipped spawning git). Reuses the cached rules with
    /// zero extra git invocations.
    pub(crate) fn merge_rules_synced(&self) -> Result<String> {
        let mark = self.merge_rules_fingerprint()?;
        if self.rules_checked.borrow().as_deref() != Some(mark.as_str())
            && self.db.is_autocommit()
            && meta_get(&self.db, RULES)?.as_deref() != Some(mark.as_str())
        {
            self.same_rules(true)?;
            crate::conflict::catch_up(self);
        }
        Ok(mark)
    }

    /// The kernel's single merge, remembered: the same three trees give the
    /// same answer under the same rules.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, true)
    }

    /// Read-only three-way merge: uses the `merges` cache rows matching the
    /// active rules fingerprint, and computes via git on a miss without
    /// mutating SQLite. Used on read-only paths like `status`.
    pub(crate) fn merge3_readonly(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, false)
    }

    /// Three-way merge that reads SQLite `merges` and buffers newly computed
    /// misses into `batch` so a conflict refresh can persist them in one
    /// SQLite write transaction instead of per-call autocommit writes.
    pub(crate) fn merge3_batched(
        &self,
        base: &str,
        ours: &str,
        theirs: &str,
        batch: &mut MergeBatch,
    ) -> Result<Merge> {
        if let Some(trivial) = trivial_merge(base, ours, theirs) {
            return Ok(trivial);
        }
        let mark = self.same_rules(true)?.unwrap_or_default();
        let key = (
            mark.clone(),
            base.to_string(),
            ours.to_string(),
            theirs.to_string(),
        );
        if let Some(cached) = batch.seen.get(&key) {
            return Ok(cached.clone());
        }
        let sql = "SELECT tree, conflicts FROM merges WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";
        if let Some((tree, conflicts)) =
            row::<(String, String)>(&self.db, sql, [&mark, base, ours, theirs])?
        {
            let conflicts = serde_json::from_str(&conflicts)?;
            let merged = Merge { tree, conflicts };
            batch.seen.insert(key, merged.clone());
            return Ok(merged);
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        test_pause("merge3_after_git");
        batch.seen.insert(key, merged.clone());
        batch.pending.push((
            mark,
            base.to_string(),
            ours.to_string(),
            theirs.to_string(),
            merged.clone(),
        ));
        Ok(merged)
    }

    fn merge3_with(&self, base: &str, ours: &str, theirs: &str, persist: bool) -> Result<Merge> {
        if let Some(trivial) = trivial_merge(base, ours, theirs) {
            return Ok(trivial);
        }
        let mark = if persist {
            self.same_rules(true)?.unwrap_or_default()
        } else {
            self.merge_rules_fingerprint()?
        };
        let sql = "SELECT tree, conflicts FROM merges WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";
        if let Some((tree, conflicts)) =
            row::<(String, String)>(&self.db, sql, [&mark, base, ours, theirs])?
        {
            let conflicts = serde_json::from_str(&conflicts)?;
            return Ok(Merge { tree, conflicts });
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        test_pause("merge3_after_git");
        if persist {
            self.db
                .prepare_cached(
                    "INSERT OR IGNORE INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
                     WHERE EXISTS (SELECT 1 FROM meta WHERE key='merge_rules' AND value=?1)",
                )?
                .execute(params![
                    mark,
                    base,
                    ours,
                    theirs,
                    merged.tree,
                    serde_json::to_string(&merged.conflicts)?,
                    now()
                ])?;
        }
        Ok(merged)
    }

    /// Once per active rules fingerprint: when the rules are not those the
    /// remembered merges were made under (a merge driver put in or taken out,
    /// say), forget older-rule rows and have every conflict worked out again
    /// atomically. `ask`: start a git to read the rules if the library cannot;
    /// at the start of a command it does not, and the first merge or status
    /// fingerprint check looks instead.
    pub(crate) fn same_rules(&self, ask: bool) -> Result<Option<String>> {
        let Some(rules) = self.git.merge_rules(ask)? else {
            return Ok(None);
        };
        let mark = format!("{:016x}", fnv(rules.as_bytes()));
        if self.rules_checked.borrow().as_deref() == Some(mark.as_str()) {
            return Ok(Some(mark));
        }
        if meta_get(&self.db, RULES)?.as_deref() != Some(mark.as_str()) {
            self.write(|db| {
                let noted = meta_get(db, RULES)?;
                if noted.as_deref() != Some(mark.as_str()) {
                    db.execute("DELETE FROM merges WHERE rules <> ?1", [&mark])?;
                    // A center that never noted any made its merges under the rules
                    // there are now, or under none that differ from git's own.
                    if noted.is_some() {
                        mark_stale(db, "")?;
                    }
                    meta_set(db, RULES, &mark)?;
                }
                Ok(())
            })?;
        }
        *self.rules_checked.borrow_mut() = Some(mark.clone());
        Ok(Some(mark))
    }
    /// Structured diff between two trees, sharing the single in-memory `Arc`
    /// cache on `Git` and falling back to SQLite `diffs` before computing.
    pub fn diff(&self, a: &str, b: &str) -> Result<Arc<[DiffEntry]>> {
        if a == b || !(is_id(a) && is_id(b)) {
            return self.git.diff(a, b);
        }
        if let Some(cached) = self.git.cached_diff(a, b) {
            return Ok(cached);
        }
        let sql = "SELECT paths, links, kinds FROM diffs WHERE a=?1 AND b=?2";
        if let Some((paths, links, kinds)) = row::<(String, String, String)>(&self.db, sql, [a, b])?
        {
            let paths: Vec<String> = serde_json::from_str(&paths)?;
            let links: HashSet<String> = serde_json::from_str(&links)?;
            if kinds.len() == paths.len() {
                let entries: Vec<DiffEntry> = paths
                    .into_iter()
                    .zip(kinds.bytes())
                    .map(|(path, k)| {
                        let link = links.contains(&path);
                        let kind = match k {
                            b'A' => DiffKind::Added,
                            b'D' => DiffKind::Deleted,
                            _ => DiffKind::Modified,
                        };
                        DiffEntry { path, link, kind }
                    })
                    .collect();
                let shared: Arc<[DiffEntry]> = Arc::from(entries);
                self.git.remember_diff(a, b, shared.clone());
                return Ok(shared);
            }
        }
        let found = self.git.diff(a, b)?;
        let paths: Vec<&str> = found.iter().map(|e| e.path.as_str()).collect();
        let links: Vec<&str> = found
            .iter()
            .filter(|e| e.link)
            .map(|e| e.path.as_str())
            .collect();
        let kinds: String = found
            .iter()
            .map(|e| match e.kind {
                DiffKind::Added => 'A',
                DiffKind::Deleted => 'D',
                DiffKind::Modified => 'M',
            })
            .collect();
        let (paths, links) = (json!(paths).to_string(), json!(links).to_string());
        self.db
            .prepare_cached(
                "INSERT OR IGNORE INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![a, b, paths, links, kinds, now()])?;
        Ok(found)
    }

    /// What differs between two trees, remembered like merges are: each
    /// path, and whether it is a submodule pointer on either side.
    pub fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        Ok(self
            .diff(a, b)?
            .iter()
            .map(|e| (e.path.clone(), e.link))
            .collect())
    }

    /// Paths that differ between two trees.
    pub fn changed_paths(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self.diff(a, b)?.iter().map(|e| e.path.clone()).collect())
    }
}

/// Maximum rows kept in each recomputable cache table (`merges`, `diffs`).
const MAX_CACHE_ROWS: i64 = 50_000;

pub(crate) fn trim_caches(db: &Connection) -> Result<()> {
    for table in ["merges", "diffs"] {
        let count: i64 =
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        if count > MAX_CACHE_ROWS {
            let drop_n = count - MAX_CACHE_ROWS;
            db.execute(
                &format!(
                    "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table} ORDER BY time ASC LIMIT ?1)"
                ),
                [drop_n],
            )?;
        }
    }
    Ok(())
}

/// The base tree to merge a version (or worktree) of `change` from.
///
/// Normally the tree of `base`. When an earlier version of the same change
/// (with `seq <= max_seq`, or any version when `max_seq` is `None`) has landed
/// and `base` does not contain that landing yet, the base is `base` with the
/// landed version on it: what is new is its difference from what already
/// landed. A landing taken back out of main does not count.
pub(crate) fn effective_base(
    store: &Store,
    change: &str,
    max_seq: Option<i64>,
    base: &str,
) -> Result<String> {
    // Landings are the commits on main's first-parent line, recorded in the
    // order they have there. A base that is a landing itself is placed by
    // that order, without asking git. Both rows come from one statement, so
    // they are of one reading of main.
    let ceiling = max_seq.unwrap_or(i64::MAX);
    let landed: Option<(String, String, String, i64, Option<i64>)> = row(
        &store.db,
        "SELECT l.main_commit, lv.tree, lv.base, l.rowid,
                (SELECT rowid FROM landings WHERE main_commit=?3)
         FROM landings l JOIN versions lv ON lv.commit_sha=l.version
         WHERE l.change_id=?1 AND lv.seq<=?2
           AND l.main_commit NOT IN (SELECT landing FROM reverted)
         ORDER BY l.rowid DESC LIMIT 1",
        params![change, ceiling, base],
    )?;
    let Some((main_commit, landed_tree, landed_base, row, base_row)) = landed else {
        return store.git.tree_of(base);
    };
    let contained = match base_row {
        Some(base_row) => row <= base_row,
        None => store.git.is_ancestor(&main_commit, base)?,
    };
    if contained {
        return store.git.tree_of(base);
    }
    if landed_base == base {
        return Ok(landed_tree);
    }
    // Based elsewhere (the directory caught up with main after the landed
    // version was made, say): what landed, moved onto `base`, by the same
    // merge as everything else. Merges are remembered, so this is worked out
    // once. If it does not go, the landing is not counted.
    let base_tree = store.git.tree_of(base)?;
    let landed_from = store.git.tree_of(&landed_base)?;
    let moved = store.merge3(&landed_from, &landed_tree, &base_tree)?;
    Ok(if moved.clean() { moved.tree } else { base_tree })
}

/// Merge one version onto a tree (usually the tree of main).
pub(crate) fn merge_onto(store: &Store, v: &VersionSnap, onto_tree: &str) -> Result<Merge> {
    let base_tree = effective_base(store, &v.change, Some(v.seq), &v.base)?;
    store.merge3(&base_tree, &v.tree, onto_tree)
}

fn trivial_merge(base: &str, ours: &str, theirs: &str) -> Option<Merge> {
    let clean = |tree: &str| Merge {
        tree: tree.to_string(),
        conflicts: vec![],
    };
    if base == ours || ours == theirs {
        return Some(clean(theirs));
    }
    if base == theirs {
        return Some(clean(ours));
    }
    None
}
