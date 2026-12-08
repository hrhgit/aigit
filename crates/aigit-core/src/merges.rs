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
    /// The kernel's single merge, remembered: the same three trees give the
    /// same answer under the same rules.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        let clean = |tree: &str| {
            Ok(Merge {
                tree: tree.to_string(),
                conflicts: vec![],
            })
        };
        if base == ours || ours == theirs {
            return clean(theirs);
        }
        if base == theirs {
            return clean(ours);
        }
        self.same_rules(true)?;
        let sql = "SELECT tree, conflicts FROM merges WHERE base=?1 AND ours=?2 AND theirs=?3";
        if let Some((tree, conflicts)) =
            row::<(String, String)>(&self.db, sql, [base, ours, theirs])?
        {
            let conflicts = serde_json::from_str(&conflicts)?;
            return Ok(Merge { tree, conflicts });
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        self.db.prepare_cached(
            "INSERT OR IGNORE INTO merges(base, ours, theirs, tree, conflicts, time) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![base, ours, theirs, merged.tree, serde_json::to_string(&merged.conflicts)?, now()])?;
        Ok(merged)
    }

    /// Once a process: when the rules are not those the remembered merges
    /// were made under (a merge driver put in or taken out, say), forget
    /// them, and have every conflict worked out again. `ask`: start a git to
    /// read the rules if the library cannot; at the start of a command it
    /// does not, and the first merge looks instead.
    ///
    /// No transaction of its own: a merge may be asked for inside one. The
    /// note of the rules is written last, so a write lost or rolled back only
    /// makes this be done again.
    pub(crate) fn same_rules(&self, ask: bool) -> Result<()> {
        if self.rules_checked.get() {
            return Ok(());
        }
        let Some(rules) = self.git.merge_rules(ask)? else {
            return Ok(());
        };
        let mark = format!("{:016x}", fnv(rules.as_bytes()));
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
        self.rules_checked.set(true);
        Ok(())
    }
}
