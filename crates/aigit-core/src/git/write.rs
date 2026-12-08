//! Creating commit objects and updating or deleting refs.
use super::exec::Out;
use super::{Git, Ident};
use crate::error::{Result, err};
use std::path::Path;

impl Git {
    pub fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        who: &Ident,
        time: i64,
    ) -> Result<String> {
        let mut args = vec!["commit-tree", tree];
        for p in parents {
            args.push("-p");
            args.push(p);
        }
        if let Some(id) = self.inside(|lib| lib.commit_tree(tree, parents, message, who, time)) {
            return Ok(id);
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
    /// it can (`inside/tree.rs`); it does not write the index back. For an
    /// index a git has just written.
    pub fn write_tree(&self, index: &str) -> Result<String> {
        if let Some(id) = self.inside(|lib| lib.write_tree(Path::new(index))) {
            return Ok(id);
        }
        self.run_env(&["write-tree"], &[("GIT_INDEX_FILE", index)], None)
    }

    /// Point the ref `name` at `new`. With `old`, only if it currently points
    /// at `old`; returns `false` when it does not. The ref of that name is
    /// written itself, never what a symbolic ref of that name points at.
    ///
    /// The library only makes refs of ours. Moving a ref from a known place
    /// is git's to do: git reads where the ref is while it holds the lock.
    /// The library reads the list of packed refs first and takes the lock
    /// after; a `git pack-refs` in between leaves it comparing with what is
    /// no longer there.
    pub fn update_ref(&self, name: &str, new: &str, old: Option<&str>) -> Result<bool> {
        if old.is_none() && self.inside(|lib| lib.create_ref(name, new)).is_some() {
            return Ok(true);
        }
        let mut args = vec!["update-ref", "--no-deref", name, new];
        if let Some(o) = old {
            args.push(o);
        }
        let out = self.exec(&args, &[], None)?;
        self.moved(name, old, out)
    }

    /// Move `name` from `old` to `new` and drop the ref `spent`, in one step
    /// of git's: both, or neither. `false`: `name` is not at `old`.
    pub fn update_and_drop(&self, name: &str, new: &str, old: &str, spent: &str) -> Result<bool> {
        let steps = format!("update {name} {new} {old}\ndelete {spent}\n");
        let args = ["update-ref", "--no-deref", "--stdin"];
        let out = self.exec(&args, &[], Some(&steps))?;
        self.moved(name, Some(old), out)
    }

    /// What became of a move that git was asked for.
    fn moved(&self, name: &str, old: Option<&str>, out: Out) -> Result<bool> {
        if out.code == 0 {
            return Ok(true);
        }
        if let Some(o) = old
            && self.ref_commit(name)?.as_deref() != Some(o)
        {
            return Ok(false);
        }
        err(
            "git",
            format!("更新引用 {name} 失败：{}", out.stderr.trim()),
        )
    }

    /// Drop the ref `name` itself. Always git's to do: taking a ref out of
    /// the packed list rewrites the whole list, and the library would write
    /// it from what it read before it had the lock.
    pub fn delete_ref(&self, name: &str) {
        let _ = self.exec(&["update-ref", "--no-deref", "-d", name], &[], None);
    }
}
