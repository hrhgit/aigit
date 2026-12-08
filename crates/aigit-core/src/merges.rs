//! The kernel's single merge, remembered. Three trees give the same answer
//! as long as the rules files are merged by are the same: the `merge.*`
//! configuration (a merge driver, `merge.default`) and the repository's
//! `info/attributes`. The `.gitattributes` that counts is in the tree merged
//! in, so it is part of the three trees already (`git/merge.rs`).
use crate::error::Result;
use crate::git::Merge;
use crate::store::{Store, fnv, mark_stale, meta_get, meta_set, now, row};
use rusqlite::params;

/// Where the rules the remembered merges were made under are noted (`meta`).
const RULES: &str = "merge_rules";

impl Store {
    /// Stable 16-hex fingerprint of the active merge rules (`merge.*` config
    /// and `info/attributes`), identical under `gix` and `git` CLI.
    pub fn merge_rules_fingerprint(&self) -> Result<String> {
        let rules = self.git.merge_rules(true)?.unwrap_or_default();
        Ok(format!("{:016x}", fnv(rules.as_bytes())))
    }

    /// The kernel's single merge, remembered: the same three trees give the
    /// same answer under the same rules.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, true)
    }

    /// Read-only three-way merge: uses the `merges` cache when its recorded
    /// `merge_rules` matches the active rules, and computes via git on a miss
    /// without mutating SQLite. Used on read-only paths like `status`.
    pub(crate) fn merge3_readonly(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.merge3_with(base, ours, theirs, false)
    }

    fn merge3_with(&self, base: &str, ours: &str, theirs: &str, persist: bool) -> Result<Merge> {
        if let Some(trivial) = trivial_merge(base, ours, theirs) {
            return Ok(trivial);
        }
        let cache_valid = if persist {
            self.same_rules(true)?;
            true
        } else {
            let mark = self.merge_rules_fingerprint()?;
            if self.rules_checked.borrow().as_deref() == Some(mark.as_str()) {
                true
            } else if meta_get(&self.db, RULES)?.as_deref() == Some(mark.as_str()) {
                *self.rules_checked.borrow_mut() = Some(mark);
                true
            } else {
                false
            }
        };
        if cache_valid {
            let sql = "SELECT tree, conflicts FROM merges WHERE base=?1 AND ours=?2 AND theirs=?3";
            if let Some((tree, conflicts)) =
                row::<(String, String)>(&self.db, sql, [base, ours, theirs])?
            {
                let conflicts = serde_json::from_str(&conflicts)?;
                return Ok(Merge { tree, conflicts });
            }
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        if persist {
            self.db.prepare_cached(
                "INSERT OR IGNORE INTO merges(base, ours, theirs, tree, conflicts, time) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![base, ours, theirs, merged.tree, serde_json::to_string(&merged.conflicts)?, now()])?;
        }
        Ok(merged)
    }

    /// Once per active rules fingerprint: when the rules are not those the
    /// remembered merges were made under (a merge driver put in or taken out,
    /// say), forget them, and have every conflict worked out again. `ask`:
    /// start a git to read the rules if the library cannot; at the start of a
    /// command it does not, and the first merge looks instead.
    ///
    /// No transaction of its own: a merge may be asked for inside one. The
    /// note of the rules is written last, so a write lost or rolled back only
    /// makes this be done again.
    pub(crate) fn same_rules(&self, ask: bool) -> Result<()> {
        let Some(rules) = self.git.merge_rules(ask)? else {
            return Ok(());
        };
        let mark = format!("{:016x}", fnv(rules.as_bytes()));
        if self.rules_checked.borrow().as_deref() == Some(mark.as_str()) {
            return Ok(());
        }
        let noted = meta_get(&self.db, RULES)?;
        if noted.as_deref() != Some(mark.as_str()) {
            self.db.execute("DELETE FROM merges", [])?;
            // A center that never noted any made its merges under the rules
            // there are now, or under none that differ from git's own.
            if noted.is_some() {
                mark_stale(&self.db, "")?;
            }
            meta_set(&self.db, RULES, &mark)?;
        }
        *self.rules_checked.borrow_mut() = Some(mark);
        Ok(())
    }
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
