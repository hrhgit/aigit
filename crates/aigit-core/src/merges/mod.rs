//! The kernel's single merge, remembered. Three trees give the same answer
//! as long as what they are merged under is the same: the merge policy
//! (`git/policy.rs`: configuration, attributes files outside the trees, the
//! git program). The `.gitattributes` that counts is in the tree merged in,
//! so it is part of the three trees already (`git/merge.rs`).
mod base;
mod diff;

pub(crate) use base::{effective_base, merge_onto, step_of};

use crate::error::Result;
use crate::git::{Merge, MergeAsk, MergePolicy};
use crate::store::{Store, mark_stale, meta_get, meta_set, now, row, test_pause};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::sync::Arc;

/// Where the key of the policy the remembered merges were made under is
/// noted (`meta`).
const RULES: &str = "merge_rules";

/// A remembered merge is used again after this long: its time is renewed,
/// so what is used stays, and what is not goes first (`trim_caches`).
const TOUCH_AFTER: i64 = 3600;
/// Merges worked out are written this many at a time (`merge_batched`).
const WRITE_EVERY: usize = 1024;

/// Merges worked out during one conflict refresh, written in one SQLite
/// write transaction at the end of each round instead of one write each.
#[derive(Default)]
pub(crate) struct MergeBatch {
    seen: HashMap<(String, MergeAsk), Merge>,
    pending: Vec<(String, MergeAsk, Merge)>,
    touched: Vec<(String, MergeAsk)>,
    written: usize,
}

const INSERT: &str =
    "INSERT OR IGNORE INTO merges(rules, base, ours, theirs, tree, conflicts, time)
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
     WHERE EXISTS (SELECT 1 FROM meta WHERE key='merge_rules' AND value=?1)";
const TOUCH: &str =
    "UPDATE merges SET time=?5 WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";
const LOOKUP: &str = "SELECT tree, conflicts, time FROM merges
     WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";

impl MergeBatch {
    /// Inside a write: what this refresh worked out, and what it used.
    /// Rows of rules that are no longer the ones in effect are not written.
    pub(crate) fn flush(&mut self, db: &Connection) -> Result<()> {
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
        let ask = MergeAsk::new(base, ours, theirs);
        let mut batch = MergeBatch::default();
        self.merge_cached(std::slice::from_ref(&ask), &mut batch, true)
            .into_iter()
            .next()
            .unwrap_or_else(|| crate::error::err("git", "合并没有结果"))
    }

    /// Many merges at once, for a conflict refresh: what is remembered is
    /// used, the rest is asked of git together (`Git::merge_many`) and kept
    /// in `batch` for its write.
    pub(crate) fn merge_batched(
        &self,
        asks: &[MergeAsk],
        batch: &mut MergeBatch,
    ) -> Vec<Result<Merge>> {
        self.merge_cached(asks, batch, false)
    }

    fn remembered(&self, key: &str, ask: &MergeAsk) -> Result<Option<(Merge, i64)>> {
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

    /// Single cache lookup, touch renewal, and write-back path shared by
    /// `merge3` and `merge_batched`.
    fn merge_cached(
        &self,
        asks: &[MergeAsk],
        batch: &mut MergeBatch,
        flush_now: bool,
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
        let missing = self.look_up_cache(&policy, asks, &mut out, batch);
        let wanted: Vec<MergeAsk> = missing.iter().map(|&i| asks[i].clone()).collect();
        if !wanted.is_empty() {
            self.compute_and_record(&policy, asks, &wanted, &mut out, batch);
        }
        if flush_now
            && (!batch.pending.is_empty() || !batch.touched.is_empty())
            && let Err(e) = self.write(|db| batch.flush(db))
        {
            return asks
                .iter()
                .map(|_| Err(crate::error::Error::new(e.code, e.message.clone())))
                .collect();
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
    ) -> Vec<usize> {
        let mut missing = vec![];
        for (i, ask) in asks.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let k = (policy.key.clone(), ask.clone());
            if let Some(known) = batch.seen.get(&k) {
                out[i] = Some(Ok(known.clone()));
                continue;
            }
            if policy.clear {
                match self.remembered(&policy.key, ask) {
                    Ok(Some((merged, time))) => {
                        if now() - time > TOUCH_AFTER {
                            batch.touched.push(k.clone());
                        }
                        batch.seen.insert(k, merged.clone());
                        out[i] = Some(Ok(merged));
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        out[i] = Some(Err(e));
                        continue;
                    }
                }
            }
            // The same merge asked twice in one round is worked out once.
            if !missing.iter().any(|&j| asks[j] == *ask) {
                missing.push(i);
            }
        }
        missing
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
        // A share at a time, each written as soon as it is known: whoever
        // stops waiting for this refresh (`refresh.lock`) finds it.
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
        if self.rules_checked.borrow().as_deref() == Some(mark) {
            return Ok(false);
        }
        let mut changed = false;
        if meta_get(&self.db, RULES)?.as_deref() != Some(mark) {
            self.write(|db| {
                let noted = meta_get(db, RULES)?;
                if noted.as_deref() != Some(mark) {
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
        *self.rules_checked.borrow_mut() = Some(mark.to_string());
        Ok(changed)
    }

    /// Keep the remembered merges and diffs within bounds, in a short write
    /// of its own: rows older than two days go first, then the least recently
    /// used over `MAX_CACHE_ROWS` (counted after expired rows are removed),
    /// at most `TRIM_STEP` rows per step per table.
    pub(crate) fn trim_caches(&self) -> Result<()> {
        let old = now() - 2 * 86400;
        self.write(|db| trim_caches_in(db, old))
    }
}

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

#[cfg(test)]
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
