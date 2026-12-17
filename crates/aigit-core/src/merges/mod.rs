//! The kernel's single merge, remembered. Three trees give the same answer
//! as long as what they are merged under is the same: the merge policy
//! (`git/policy.rs`: configuration, attributes files outside the trees, the
//! git program). The `.gitattributes` that counts is in the tree merged in,
//! so it is part of the three trees already (`git/merge.rs`).
mod base;
mod diff;
#[cfg(feature = "native-store")]
pub(crate) mod native;

pub(crate) use base::{effective_base, merge_onto};

use crate::error::Result;
use crate::git::{Merge, MergeAsk, MergePolicy};
use crate::store::Connection;
use crate::store::{Store, mark_stale, meta_get, meta_set, now, row, test_pause};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Where the key of the policy the remembered merges were made under is
/// noted (`meta`).
const RULES: &str = "merge_rules";

/// A remembered merge is used again after this long: its time is renewed,
/// so what is used stays, and what is not goes first (`trim_caches`).
const TOUCH_AFTER: i64 = 3600;
/// Merges worked out are written this many at a time (`merge_batched`).
const WRITE_EVERY: usize = 1024;

/// A pairwise comparison needs paths only. Intermediate results and
/// public answers must name trees that are still in the object store.
#[derive(Clone, Copy)]
pub(crate) enum MergeNeed<'a> {
    Paths,
    /// A particular tree already verified by this pass need not be checked twice.
    Tree(Option<&'a str>),
}

/// Merges worked out during one conflict refresh, written in one SQLite
/// write transaction at the end of each round instead of one write each.
#[derive(Default)]
pub(crate) struct MergeBatch {
    seen: HashMap<(String, MergeAsk), Merge>,
    pending: Vec<(String, MergeAsk, Merge)>,
    touched: Vec<(String, MergeAsk)>,
    written: usize,
}

const INSERT: &str = "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
     WHERE EXISTS (SELECT 1 FROM meta WHERE key='merge_rules' AND value=?1)
     ON CONFLICT(rules, base, ours, theirs) DO UPDATE
       SET tree=excluded.tree, conflicts=excluded.conflicts, time=excluded.time
     WHERE tree<>excluded.tree OR conflicts<>excluded.conflicts";
const TOUCH: &str =
    "UPDATE merges SET time=?5 WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";
const LOOKUP: &str = "SELECT tree, conflicts, time FROM merges
     WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";

impl MergeBatch {
    /// Inside a write: what this refresh worked out, and what it used.
    /// Rows of rules that are no longer the ones in effect are not written.
    pub(crate) fn flush(&mut self, db: &Connection) -> Result<()> {
        #[cfg(feature = "native-store")]
        {
            let written = self.pending.len();
            crate::merges::native::flush(db, self)?;
            self.written += written;
            self.pending.clear();
            self.touched.clear();
            return Ok(());
        }
        #[cfg(not(feature = "native-store"))]
        {
            let ts = now();
            for (key, ask, merged) in &self.pending {
                db.prepare_cached(INSERT)?.execute(params![
                    key,
                    ask.base,
                    ask.ours,
                    ask.theirs,
                    merged.tree,
                    serde_json::to_string(&merged.conflicts)?,
                    ts
                ])?;
            }
            for (key, ask) in &self.touched {
                db.prepare_cached(TOUCH)?
                    .execute(params![key, ask.base, ask.ours, ask.theirs, ts])?;
            }
            // Kept until written: a write that fails is tried again later.
            self.written += self.pending.len();
            self.pending.clear();
            self.touched.clear();
            Ok(())
        }
    }

    /// Whether any newly computed or touched cache rows await a SQLite flush.
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.touched.is_empty()
    }

    /// Whether this refresh added merges to remember.
    pub(crate) fn wrote(&self) -> bool {
        self.written > 0 || !self.pending.is_empty()
    }

    fn record(&mut self, policy: &MergePolicy, ask: &MergeAsk, merged: &Merge) {
        let k = (policy.key.clone(), ask.clone());
        if self.seen.insert(k, merged.clone()).is_none() && policy.clear {
            self.pending
                .push((policy.key.clone(), ask.clone(), merged.clone()));
        }
    }
}

impl Store {
    /// The merge policy in effect (asking git when the library cannot say).
    pub(crate) fn policy(&self) -> Result<Arc<MergePolicy>> {
        match self.git.merge_policy(true)? {
            Some(p) => Ok(p),
            None => crate::error::err("git", "读不出合并规则"),
        }
    }

    /// The kernel's single merge, remembered: the same three trees give the
    /// same answer under the same rules.
    pub(crate) fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge_with_known_tree(base, ours, theirs, None)
    }

    pub(crate) fn merge_with_known_tree(
        &self,
        base: &str,
        ours: &str,
        theirs: &str,
        verified: Option<&str>,
    ) -> Result<Merge> {
        let mut batch = MergeBatch::default();
        let answer =
            self.merge_with_known_tree_batched(base, ours, theirs, verified, &mut batch)?;
        if batch.has_pending() {
            self.write(|db| batch.flush(db))?;
        }
        Ok(answer)
    }

    pub(crate) fn merge_with_known_tree_batched(
        &self,
        base: &str,
        ours: &str,
        theirs: &str,
        verified: Option<&str>,
        batch: &mut MergeBatch,
    ) -> Result<Merge> {
        let ask = MergeAsk::new(base, ours, theirs);
        self.merge_batched(std::slice::from_ref(&ask), batch, MergeNeed::Tree(verified))
            .into_iter()
            .next()
            .unwrap_or_else(|| crate::error::err("git", "合并没有结果"))
    }

    fn remembered(&self, key: &str, ask: &MergeAsk) -> Result<Option<(Merge, i64)>> {
        #[cfg(feature = "native-store")]
        return crate::merges::native::remembered(&self.db, key, ask);
        #[cfg(not(feature = "native-store"))]
        {
            let found = row::<(String, String, i64)>(
                &self.db,
                LOOKUP,
                [key, &ask.base, &ask.ours, &ask.theirs],
            )?;
            let Some((tree, conflicts, time)) = found else {
                return Ok(None);
            };
            let conflicts = serde_json::from_str(&conflicts)?;
            Ok(Some((Merge { tree, conflicts }, time)))
        }
    }

    /// Look up cached merges, checking objects only when needed, then
    /// ask Git for all misses together. The caller flushes the batch.
    pub(crate) fn merge_batched(
        &self,
        asks: &[MergeAsk],
        batch: &mut MergeBatch,
        need: MergeNeed<'_>,
    ) -> Vec<Result<Merge>> {
        let mut out: Vec<Option<Result<Merge>>> = asks
            .iter()
            .map(|a| trivial_merge(&a.base, &a.ours, &a.theirs).map(Ok))
            .collect();
        if out.iter().all(Option::is_some) {
            return out.into_iter().map(Option::unwrap).collect();
        }
        let policy = match self.policy() {
            Ok(p) => p,
            Err(e) => {
                return out
                    .into_iter()
                    .map(|r| {
                        r.unwrap_or_else(|| {
                            Err(crate::error::Error::new(e.code, e.message.clone()))
                        })
                    })
                    .collect();
            }
        };
        self.look_up_cache(&policy, asks, &mut out, batch, need);
        let mut unique = HashSet::new();
        let wanted: Vec<_> = asks
            .iter()
            .zip(&out)
            .filter(|(ask, result)| result.is_none() && unique.insert(*ask))
            .map(|(ask, _)| ask.clone())
            .collect();
        if !wanted.is_empty() {
            self.compute_and_record(&policy, asks, &wanted, &mut out, batch);
        }
        out.into_iter()
            .zip(asks)
            .map(|(r, ask)| {
                r.unwrap_or_else(|| {
                    let k = (policy.key.clone(), ask.clone());
                    batch
                        .seen
                        .get(&k)
                        .cloned()
                        .ok_or_else(|| crate::error::Error::new("git", "合并没有结果"))
                })
            })
            .collect()
    }

    fn look_up_cache(
        &self,
        policy: &MergePolicy,
        asks: &[MergeAsk],
        out: &mut [Option<Result<Merge>>],
        batch: &mut MergeBatch,
        need: MergeNeed<'_>,
    ) {
        let mut hits = Vec::new();
        for (i, ask) in asks.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let k = (policy.key.clone(), ask.clone());
            let merged = if let Some(known) = batch.seen.get(&k) {
                known.clone()
            } else if policy.clear {
                match self.remembered(&policy.key, ask) {
                    Ok(Some((merged, time))) => {
                        if now() - time > TOUCH_AFTER {
                            batch.touched.push(k.clone());
                        }
                        batch.seen.insert(k, merged.clone());
                        merged
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        out[i] = Some(Err(e));
                        continue;
                    }
                }
            } else {
                continue;
            };
            if let MergeNeed::Tree(verified) = need
                && verified != Some(merged.tree.as_str())
            {
                hits.push((i, merged.tree.clone()));
            }
            out[i] = Some(Ok(merged));
        }
        if hits.is_empty() {
            return;
        }
        let missing = self.git.missing_trees(hits.iter().map(|(_, t)| t.as_str()));
        for (i, tree) in hits {
            match &missing {
                Ok(absent) if absent.contains(&tree) => {
                    // Drop the in-memory hit too: record() will repair the row.
                    batch.seen.remove(&(policy.key.clone(), asks[i].clone()));
                    out[i] = None;
                }
                Ok(_) => {}
                Err(e) => out[i] = Some(Err(crate::error::Error::new(e.code, e.message.clone()))),
            }
        }
    }

    fn compute_and_record(
        &self,
        policy: &MergePolicy,
        asks: &[MergeAsk],
        wanted: &[MergeAsk],
        out: &mut [Option<Result<Merge>>],
        batch: &mut MergeBatch,
    ) {
        let mut answers = Vec::with_capacity(wanted.len());
        // Write each completed share so concurrent refreshes can reuse it.
        for share in wanted.chunks(WRITE_EVERY) {
            answers.extend(self.git.merge_many(share));
            if share.len() < wanted.len() && policy.clear {
                for (ask, answer) in share.iter().zip(&answers[answers.len() - share.len()..]) {
                    if let Ok(merged) = answer {
                        batch.record(policy, ask, merged);
                    }
                }
                let _ = self.write(|db| batch.flush(db));
            }
        }
        test_pause("merge3_after_git");
        for (ask, answer) in wanted.iter().zip(answers) {
            if let Ok(merged) = &answer {
                batch.record(policy, ask, merged);
            } else if let Err(e) = &answer {
                // Failures are not remembered: every one asking gets it.
                for (i, a) in asks.iter().enumerate() {
                    if out[i].is_none() && a == ask {
                        out[i] = Some(Err(crate::error::Error::new(e.code, e.message.clone())));
                    }
                }
            }
        }
    }

    /// Single place (`reconcile`) that checks whether the active merge policy
    /// changed since the remembered merges were made. Always reads via git
    /// when the library cannot answer (never skips). When the key differs,
    /// clears older rows and marks every conflict stale atomically. Returns
    /// `true` if the stored rules changed.
    pub(crate) fn sync_merge_rules(&self) -> Result<bool> {
        let policy = self.policy()?;
        let mark = policy.key.as_str();
        if self.request.rules_checked.borrow().as_deref() == Some(mark) {
            return Ok(false);
        }
        let mut changed = false;
        if meta_get(&self.db, RULES)?.as_deref() != Some(mark) {
            self.write(|db| {
                let noted = meta_get(db, RULES)?;
                if noted.as_deref() != Some(mark) {
                    #[cfg(feature = "native-store")]
                    crate::merges::native::rules_changed(db, mark)?;
                    #[cfg(not(feature = "native-store"))]
                    db.execute("DELETE FROM merges WHERE rules <> ?1", [mark])?;
                    // Treat a missing `meta["merge_rules"]` key conservatively as a
                    // rule change so conflicts are always recomputed when lost.
                    mark_stale(db, "")?;
                    changed = true;
                    meta_set(db, RULES, mark)?;
                }
                Ok(())
            })?;
        }
        *self.request.rules_checked.borrow_mut() = Some(mark.to_string());
        Ok(changed)
    }

    /// Keep the remembered merges and diffs within bounds, in a short write
    /// of its own: rows older than two days go first, then the least recently
    /// used over `MAX_CACHE_ROWS` (counted after expired rows are removed),
    /// at most `TRIM_STEP` rows per step per table.
    pub(crate) fn trim_caches(&self) -> Result<()> {
        #[cfg(feature = "native-store")]
        return crate::merges::native::trim(self, now() - 2 * 86400);
        #[cfg(not(feature = "native-store"))]
        {
            let old = now() - 2 * 86400;
            self.write(|db| trim_caches_in(db, old))
        }
    }
}

#[cfg(not(feature = "native-store"))]
fn trim_caches_in(db: &Connection, old: i64) -> Result<()> {
    for table in ["merges", "diffs"] {
        db.execute(
            &format!(
                "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table}
                 WHERE time < ?1 ORDER BY time ASC LIMIT ?2)"
            ),
            params![old, TRIM_STEP],
        )?;
        let count: i64 =
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        let over = (count - MAX_CACHE_ROWS).max(0);
        if over > 0 {
            db.execute(
                &format!(
                    "DELETE FROM {table} WHERE rowid IN
                     (SELECT rowid FROM {table} ORDER BY time ASC LIMIT ?1)"
                ),
                [over.min(TRIM_STEP)],
            )?;
        }
    }
    Ok(())
}

/// Maximum rows kept in each recomputable cache table (`merges`, `diffs`).
const MAX_CACHE_ROWS: i64 = 50_000;
/// Most rows deleted from one table in one trim, so the write stays short.
const TRIM_STEP: i64 = 2_000;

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

#[cfg(all(test, not(feature = "native-store")))]
mod tests {
    use super::*;
    use crate::store::SCHEMA;

    fn seed_cache(db: &Connection, fresh: i64, expired: i64, cutoff: i64) {
        for i in 0..expired {
            let t = cutoff - 100 - i;
            db.execute(
                "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                 VALUES('r', ?1, 'o', 't', 'tr', '[]', ?2)",
                params![format!("exp-{i}"), t],
            )
            .unwrap();
            db.execute(
                "INSERT INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, 'b', '[]', '[]', '{}', ?2)",
                params![format!("exp-{i}"), t],
            )
            .unwrap();
        }
        for i in 0..fresh {
            let t = cutoff + 100 + i;
            db.execute(
                "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                 VALUES('r', ?1, 'o', 't', 'tr', '[]', ?2)",
                params![format!("fresh-{i}"), t],
            )
            .unwrap();
            db.execute(
                "INSERT INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, 'b', '[]', '[]', '{}', ?2)",
                params![format!("fresh-{i}"), t],
            )
            .unwrap();
        }
    }

    #[test]
    fn trim_caches_counts_overflow_after_deleting_expired_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let cutoff = 1_000_000i64;
        // 49_500 fresh + 1_000 expired = 50_500 total (> MAX_CACHE_ROWS = 50_000).
        // Deleting the 1_000 expired rows already brings each table to 49_500 <= 50_000,
        // so zero fresh rows may be evicted.
        let tx = db.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS - 500, 1_000, cutoff);
        tx.commit().unwrap();

        let tx = db.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                remain,
                MAX_CACHE_ROWS - 500,
                "{table} must keep all fresh rows when deleting expired brings count under cap"
            );
        }

        // 50_300 fresh + 200 expired: delete 200 expired, then 300 oldest fresh -> MAX_CACHE_ROWS.
        let db2 = Connection::open_in_memory().unwrap();
        db2.execute_batch(SCHEMA).unwrap();
        let tx = db2.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS + 300, 200, cutoff);
        tx.commit().unwrap();

        let tx = db2.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db2
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(remain, MAX_CACHE_ROWS, "{table} must trim down to cap");
        }

        // 52_001 fresh + 5 expired: step 1 deletes 5 expired, step 2 deletes TRIM_STEP (2_000)
        // of the 2_001 overflow -> MAX_CACHE_ROWS + 1.
        let db3 = Connection::open_in_memory().unwrap();
        db3.execute_batch(SCHEMA).unwrap();
        let tx = db3.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS + TRIM_STEP + 1, 5, cutoff);
        tx.commit().unwrap();

        let tx = db3.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db3
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                remain,
                MAX_CACHE_ROWS + 1,
                "{table} must apply TRIM_STEP independently to post-expiry overflow"
            );
        }
    }
}
