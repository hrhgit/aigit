//! Creating commit objects and updating or deleting refs.
use super::exec::Out;
use super::{Git, Ident};
use crate::error::{Error, Result};
use serde_json::json;
use std::path::Path;

/// Outcome of a compare-and-swap ref update (`Git::update_ref` / `Git::update_and_drop`).
///
/// Classified strictly by re-reading the ref after a failed `git update-ref`,
/// never by parsing git's localized stderr text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefUpdate {
    /// The ref was moved (or created) to `new` by this call.
    Moved,
    /// Another writer already moved the ref to `new`.
    AlreadyThere,
    /// Another writer moved the ref to a different value (`None` if deleted).
    Raced { now: Option<String> },
    /// The ref stayed at `old`; git could not take its lock or failed otherwise.
    LockBusy { detail: String },
}

impl RefUpdate {
    /// Whether the ref now points at the requested target commit.
    pub fn is_at_target(&self) -> bool {
        matches!(self, RefUpdate::Moved | RefUpdate::AlreadyThere)
    }

    /// Return `Ok(true)` if at target, `Ok(false)` if raced to another commit,
    /// or `Err("git")` with git's stderr detail on `LockBusy`.
    pub fn require_moved(self, name: &str) -> Result<bool> {
        match self {
            RefUpdate::Moved | RefUpdate::AlreadyThere => Ok(true),
            RefUpdate::Raced { .. } => Ok(false),
            RefUpdate::LockBusy { detail } => {
                let e = Error::new("git", format!("更新引用 {name} 失败：{detail}"));
                Err(e.with(json!({"detail": detail})))
            }
        }
    }
}

impl Git {
    pub fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        who: &Ident,
        time: i64,
    ) -> Result<String> {
        if let Some(id) = self.inside(|lib| lib.commit_tree(tree, parents, message, who, time)) {
            return Ok(id);
        }
        let mut args = vec!["commit-tree", tree];
        for p in parents {
            args.push("-p");
            args.push(p);
        }
        let date = format!("{time} +0000");
        let envs = [
            ("GIT_AUTHOR_NAME", who.name.as_str()),
            ("GIT_AUTHOR_EMAIL", who.email.as_str()),
            ("GIT_AUTHOR_DATE", date.as_str()),
            ("GIT_COMMITTER_NAME", who.name.as_str()),
            ("GIT_COMMITTER_EMAIL", who.email.as_str()),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ];
        self.run_env(&args, &envs, Some(message))
    }

    /// The tree that the index file `index` describes, stored, as
    /// `git write-tree` with that index stores it. The library does it when
    /// it can (`aigit-git/src/repository/tree.rs`); it does not write the index back. For an
    /// index a git has just written.
    pub fn write_tree(&self, index: &str) -> Result<String> {
        if let Some(id) = self.inside(|lib| lib.write_tree(Path::new(index))) {
            return Ok(id);
        }
        self.run_env(&["write-tree"], &[("GIT_INDEX_FILE", index)], None)
    }

    /// Point the ref `name` (or detached `"HEAD"`) at `new`, optionally with
    /// reflog message `message`.
    ///
    /// - `old == None`: unconditional update (uses the library fast path for
    ///   our own refs when `message` is `None`).
    /// - `old == Some("")`: create only if missing (passes the zero OID to git).
    /// - `old == Some(sha)`: compare-and-swap from `sha` to `new`.
    ///
    /// The ref of that name is written itself (`--no-deref`), never what a
    /// symbolic ref points at. On failure, the ref is re-read to distinguish
    /// `AlreadyThere`, `Raced`, and `LockBusy` without inspecting stderr text.
    pub fn update_ref(
        &self,
        name: &str,
        new: &str,
        old: Option<&str>,
        message: Option<&str>,
    ) -> Result<RefUpdate> {
        if old.is_none()
            && message.is_none()
            && self.inside(|lib| lib.create_ref(name, new)).is_some()
        {
            return Ok(RefUpdate::Moved);
        }
        let zeros;
        let mut args = vec!["update-ref", "--no-deref"];
        if let Some(msg) = message {
            args.push("-m");
            args.push(msg);
        }
        args.push(name);
        args.push(new);
        if let Some(o) = old {
            if o.is_empty() {
                zeros = "0".repeat(new.len());
                args.push(&zeros);
            } else {
                args.push(o);
            }
        }
        let out = self.exec(&args, &[], None)?;
        self.classify_ref_update(name, new, old, out)
    }

    /// The caller also requires this branch to remain checked out. Only
    /// ordinary linked worktree branches qualify for a direct loose update.
    pub fn advance_checkout_branch(
        &self,
        name: &str,
        new: &str,
        old: &str,
        message: &str,
    ) -> Result<RefUpdate> {
        let result = self.inside(|lib| lib.advance_checkout_branch(self, name, new, old, message));
        match result {
            Some(Ok(RefUpdate::LockBusy { detail })) => {
                self.classify_ref_failure(name, new, Some(old), detail)
            }
            Some(Ok(outcome)) => Ok(outcome),
            // A failed append can leave a history entry even though the
            // branch is still at old. Keep the journal and its witness in
            // that case: "busy" would cause the scheduler to append again.
            Some(Err(e)) => match self.classify_ref_failure(name, new, Some(old), e.to_string())? {
                RefUpdate::LockBusy { detail } => Err(Error::new(
                    "git",
                    format!("引用 {name} 的历史可能只写了一部分：{detail}"),
                )),
                outcome => Ok(outcome),
            },
            None => self.update_ref(name, new, Some(old), Some(message)),
        }
    }

    /// Move `name` from `old` to `new` and drop the ref `spent`, in one step
    /// of git's: both, or neither.
    pub fn update_and_drop(
        &self,
        name: &str,
        new: &str,
        old: &str,
        spent: &str,
    ) -> Result<RefUpdate> {
        let steps = format!("update {name} {new} {old}\ndelete {spent}\n");
        let args = ["update-ref", "--no-deref", "--stdin"];
        let out = self.exec(&args, &[], Some(&steps))?;
        self.classify_ref_update(name, new, Some(old), out)
    }

    /// Classify the outcome of a `git update-ref` call solely by exit status
    /// and re-reading the ref's current value.
    fn classify_ref_update(
        &self,
        name: &str,
        new: &str,
        old: Option<&str>,
        out: Out,
    ) -> Result<RefUpdate> {
        if out.code == 0 {
            return Ok(RefUpdate::Moved);
        }
        self.classify_ref_failure(name, new, old, out.stderr.trim().to_string())
    }

    fn classify_ref_failure(
        &self,
        name: &str,
        new: &str,
        old: Option<&str>,
        detail: String,
    ) -> Result<RefUpdate> {
        let now = if name == "HEAD" {
            self.rev("HEAD")?
        } else {
            self.ref_commit(name)?
        };
        let expected = old.filter(|o| !o.is_empty());
        if now.as_deref() == Some(new) && expected != Some(new) {
            return Ok(RefUpdate::AlreadyThere);
        }
        if old.is_some() && now.as_deref() != expected {
            return Ok(RefUpdate::Raced { now });
        }
        Ok(RefUpdate::LockBusy { detail })
    }

    /// Drop the ref `name` itself. Always git's to do: taking a ref out of
    /// the packed list rewrites the whole list, and the library would write
    /// it from what it read before it had the lock.
    pub fn delete_ref(&self, name: &str) {
        let _ = self.exec(&["update-ref", "--no-deref", "-d", name], &[], None);
    }
}
