//! The kernel's single merge, remembered. Three trees give the same answer
//! as long as what they are merged under is the same: the merge policy
//! (`git/policy.rs`: configuration, attributes files outside the trees, the
//! git program). The `.gitattributes` that counts is in the tree merged in,
//! so it is part of the three trees already (`git/merge.rs`).
mod base;
mod diff;

pub(crate) use base::{effective_base, merge_onto};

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
}

impl Store {
    /// The merge policy in effect, as `status` shows it: 16 hex digits.
    pub fn merge_rules_fingerprint(&self) -> Result<String> {
        Ok(self.policy()?.fingerprint.clone())
    }

    /// The merge policy in effect (asking git when the library cannot say).
    pub(crate) fn policy(&self) -> Result<Arc<MergePolicy>> {
        match self.git.merge_policy(true)? {
            Some(p) => Ok(p),
            None => crate::error::err("git", "读不出合并规则"),
        }
    }

    /// Active merge-rules fingerprint, syncing `meta.merge_rules` and catching
    /// up stale conflicts when rules changed since the last check (e.g. under
    /// `AIGIT_NO_LIB=1`, `includeIf`, or `worktreeConfig` where `reconcile`'s
    /// `same_rules(false)` skipped spawning git). Reuses the cached policy
    /// with zero extra git invocations.
    pub(crate) fn merge_rules_synced(&self) -> Result<String> {
        let policy = self.policy()?;
        if self.rules_checked.borrow().as_deref() != Some(policy.key.as_str())
            && self.db.is_autocommit()
            && meta_get(&self.db, RULES)?.as_deref() != Some(policy.key.as_str())
        {
            self.same_rules(true)?;
            crate::conflict::catch_up(self);
        }
        Ok(policy.fingerprint.clone())
    }

    /// The kernel's single merge, remembered: the same three trees give the
    /// same answer under the same rules.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, true)
    }

    /// Read-only three-way merge: uses remembered merges, and asks git on a
    /// miss without writing to SQLite. For read-only paths like `status`.
    pub(crate) fn merge3_readonly(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, false)
    }

    fn merge3_with(&self, base: &str, ours: &str, theirs: &str, persist: bool) -> Result<Merge> {
        if let Some(trivial) = trivial_merge(base, ours, theirs) {
            return Ok(trivial);
        }
        let synced = if persist {
            self.same_rules(true)?
        } else {
            None
        };
        let policy = match synced {
            Some(policy) => policy,
            None => self.policy()?,
        };
        let ask = MergeAsk::new(base, ours, theirs);
        if policy.clear
            && let Some((merged, time)) = self.remembered(&policy.key, &ask)?
        {
            if persist && now() - time > TOUCH_AFTER {
                self.db.prepare_cached(TOUCH)?.execute(params![
                    policy.key,
                    base,
                    ours,
                    theirs,
                    now()
                ])?;
            }
            return Ok(merged);
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        test_pause("merge3_after_git");
        if persist && policy.clear {
            self.db.prepare_cached(INSERT)?.execute(params![
                policy.key,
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

    /// Writes a share of merges just worked out (`merge_batched`). It is
    /// only a head start for others: on failure they stay pending and are
    /// written with the rest.
    fn remember_share(
        &self,
        share: &[MergeAsk],
        answers: &[Result<Merge>],
        key: &str,
        batch: &mut MergeBatch,
    ) {
        for (ask, answer) in share.iter().zip(answers) {
            if let Ok(merged) = answer {
                let k = (key.to_string(), ask.clone());
                if batch.seen.insert(k, merged.clone()).is_none() {
                    batch
                        .pending
                        .push((key.to_string(), ask.clone(), merged.clone()));
                }
            }
        }
        let _ = self.write(|db| batch.flush(db));
    }

    /// What of `asks` is known without git: trivial merges, ones this
    /// refresh already has, and remembered ones (when the rules are clear).
    /// The rest are `missing`, each different merge once.
    fn look_up(
        &self,
        policy: &MergePolicy,
        asks: &[MergeAsk],
        batch: &mut MergeBatch,
    ) -> (Vec<Option<Result<Merge>>>, Vec<usize>) {
        let mut out: Vec<Option<Result<Merge>>> = asks.iter().map(|_| None).collect();
        let mut missing: Vec<usize> = vec![];
        for (i, ask) in asks.iter().enumerate() {
            if let Some(trivial) = trivial_merge(&ask.base, &ask.ours, &ask.theirs) {
                out[i] = Some(Ok(trivial));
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
        (out, missing)
    }

    /// Many merges at once, for a conflict refresh: what is remembered is
    /// used, the rest is asked of git together (`Git::merge_many`) and kept
    /// in `batch` for its write.
    pub(crate) fn merge_batched(
        &self,
        asks: &[MergeAsk],
        batch: &mut MergeBatch,
    ) -> Vec<Result<Merge>> {
        let policy = match self.same_rules(true) {
            Ok(Some(p)) => p,
            Ok(None) => {
                return asks
                    .iter()
                    .map(|_| crate::error::err("git", "读不出合并规则"))
                    .collect();
            }
            Err(e) => {
                let copy = |_| Err(crate::error::Error::new(e.code, e.message.clone()));
                return asks.iter().map(copy).collect();
            }
        };
        let (mut out, missing) = self.look_up(&policy, asks, batch);
        let wanted: Vec<MergeAsk> = missing.iter().map(|&i| asks[i].clone()).collect();
        // A share at a time, each written as soon as it is known: whoever
        // stops waiting for this refresh (`refresh.lock`) finds it.
        let mut answers = Vec::with_capacity(wanted.len());
        for share in wanted.chunks(WRITE_EVERY) {
            answers.extend(self.git.merge_many(share));
            if share.len() < wanted.len() && policy.clear {
                self.remember_share(
                    share,
                    &answers[answers.len() - share.len()..],
                    &policy.key,
                    batch,
                );
            }
        }
        test_pause("merge3_after_git");
        for (ask, answer) in wanted.into_iter().zip(answers) {
            if let Ok(merged) = &answer {
                let k = (policy.key.clone(), ask.clone());
                // Not yet in `seen`: not written with an earlier share.
                if batch.seen.insert(k, merged.clone()).is_none() && policy.clear {
                    batch
                        .pending
                        .push((policy.key.clone(), ask, merged.clone()));
                }
            }
            // Failures are not remembered: every one asking gets it.
            else if let Err(e) = &answer {
                for (i, a) in asks.iter().enumerate() {
                    if out[i].is_none() && *a == ask {
                        out[i] = Some(Err(crate::error::Error::new(e.code, e.message.clone())));
                    }
                }
            }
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

    /// Once per merge policy: when it is not the one the remembered merges
    /// were made under (a merge driver put in or taken out, a new git, say),
    /// forget older rows and have every conflict worked out again
    /// atomically. `ask`: start a git to read the rules if the library
    /// cannot; at the start of a command it does not, and the first merge or
    /// status check looks instead.
    pub(crate) fn same_rules(&self, ask: bool) -> Result<Option<Arc<MergePolicy>>> {
        let Some(policy) = self.git.merge_policy(ask)? else {
            return Ok(None);
        };
        let mark = policy.key.as_str();
        if self.rules_checked.borrow().as_deref() == Some(mark) {
            return Ok(Some(policy));
        }
        if meta_get(&self.db, RULES)?.as_deref() != Some(mark) {
            self.write(|db| {
                let noted = meta_get(db, RULES)?;
                if noted.as_deref() != Some(mark) {
                    db.execute("DELETE FROM merges WHERE rules <> ?1", [mark])?;
                    // A center that never noted any made its merges under the rules
                    // there are now, or under none that differ from git's own.
                    if noted.is_some() {
                        mark_stale(db, "")?;
                    }
                    meta_set(db, RULES, mark)?;
                }
                Ok(())
            })?;
        }
        *self.rules_checked.borrow_mut() = Some(mark.to_string());
        Ok(Some(policy))
    }

    /// Keep the remembered merges and diffs within bounds, in a short write
    /// of its own: rows older than two days go, then the least recently
    /// used over `MAX_CACHE_ROWS`, at most `TRIM_STEP` rows a table a time.
    pub(crate) fn trim_caches(&self) -> Result<()> {
        let old = now() - 2 * 86400;
        self.write(|db| {
            for table in ["merges", "diffs"] {
                let count: i64 =
                    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
                let over = (count - MAX_CACHE_ROWS).max(0);
                db.execute(
                    &format!(
                        "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table}
                         WHERE time < ?1 ORDER BY time ASC LIMIT ?2)"
                    ),
                    params![old, TRIM_STEP],
                )?;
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
        })
    }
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
