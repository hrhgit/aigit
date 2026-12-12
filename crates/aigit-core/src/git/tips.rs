//! Checking multiple direct commit refs and their trees together. Results
//! live for one pass only: refs can move, objects can be pruned.
use super::{CommitInfo, Git, Ident};
use crate::error::{Result, err};
use std::collections::{HashMap, HashSet};

impl Git {
    /// Read direct commits under `prefix` for which the result tree is
    /// available. A missing or changed ref is handled by its owner.
    pub(crate) fn commit_tips(
        &self,
        prefix: &str,
        names: &[String],
        bases: &[String],
    ) -> Result<HashMap<String, CommitInfo>> {
        if names.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tips = HashMap::new();
        if self.has_library() {
            for name in names {
                if let Some(id) = self.ref_commit(name)?
                    && let Ok(info) = self.commit_info(&id)
                {
                    tips.insert(name.clone(), info);
                }
            }
        } else {
            // Exact names (no rev-parse guessing) and the commit material in
            // one Git, including complete multi-line messages. Only our own
            // commits, which cannot have embedded NULs, are reused.
            let format = concat!(
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00",
                "%(tree)%00%(parent)%00%(authorname)%00%(authoremail:trim)%00%(contents)%00"
            );
            let out = self.exec(&["for-each-ref", format, prefix], &[], None)?;
            if out.code != 0 {
                // A single missing object must not stop the rest of the
                // queue. Unreadable refs are rechecked one at a time.
                return Ok(tips);
            }
            let wanted: HashSet<_> = names.iter().map(String::as_str).collect();
            for record in out.stdout.split("\0\n").filter(|s| !s.is_empty()) {
                let mut fields = record.split('\0');
                let Some(name) = fields.next().filter(|n| wanted.contains(n)) else {
                    continue;
                };
                let mut next = || fields.next().unwrap_or_default();
                let sha = next();
                if next() != "commit" || !next().is_empty() {
                    continue;
                }
                let tree = next();
                let parents = next().split_whitespace().map(str::to_owned).collect();
                let author = Ident {
                    name: next().to_owned(),
                    email: next().to_owned(),
                };
                let message = next().to_owned();
                if !super::is_id(sha) || !super::is_id(tree) || fields.next().is_some() {
                    return err("git", format!("读不出引用 {name} 的提交"));
                }
                tips.insert(
                    name.to_owned(),
                    CommitInfo {
                        sha: sha.to_owned(),
                        tree: tree.to_owned(),
                        parents,
                        author,
                        message,
                        ..CommitInfo::default()
                    },
                );
            }
        }
        let missing = self.check_trees(tips.values().map(|info| info.tree.as_str()), bases)?;
        tips.retain(|_, info| !missing.contains(&info.tree));
        Ok(tips)
    }
}
