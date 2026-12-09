//! Applying merged trees to worktree files, guarding ignored files, and moving HEAD/index.
use super::WorkDir;
use super::paths::{files_below, test_edit};
use super::snapshot::INDEX;
use super::state::Merging;
use crate::mirror;
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{Store, failpoint, now, test_pause};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;

impl WorkDir {
    /// Change the files from tree `from` (what `snapshot` just saw) to tree `to`.
    /// If any file to be changed was touched in between, nothing is changed.
    pub(super) fn apply(&self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        test_edit(&self.root);
        let index = self.gitdir.join(INDEX).to_string_lossy().into_owned();
        let lost = self.ignored_in_the_way(from, to, &index)?;
        if !lost.is_empty() {
            // A directory that is in the way may hold very many.
            let named: Vec<&str> = lost.iter().take(20).map(String::as_str).collect();
            let more = match lost.len() - named.len() {
                0 => String::new(),
                more => format!("，还有 {more} 个"),
            };
            let text = format!(
                "没有动文件：这些位置上有被 git 忽略的文件（或者名字不是 UTF-8、没法向 git 问清的文件），而要放进来的内容在同样的位置有文件，git 会不声不响地盖掉它们：{}{more}。把它们挪走或者删掉之后再运行",
                named.join("、")
            );
            let data = json!({"ignored": named, "ignored_count": lost.len()});
            return Err(Error::new("changed", text).with(data));
        }
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let read = ["read-tree", "-m", "-u", from, to];
        let out = self.git.exec(&read, &env, None)?;
        if out.code != 0 {
            let text = "没能把新内容并进文件：要改的文件在这期间被动过，或者有 git 不管的文件挡着。这次并入整体放弃，一个文件都没改";
            let data = json!({"detail": out.stderr.trim()});
            return Err(Error::new("changed", text).with(data));
        }
        // Stopped here, nothing says yet that the files have taken main in.
        // The next run reads them as they are, and merging main in again
        // changes nothing.
        failpoint("merge_files");
        Ok(())
    }

    /// What git ignores here and does not track, lying where `to` puts a
    /// file that `from` has not. Git writes over such files without a word
    /// (what is ignored may be thrown away, to git), and no snapshot has
    /// them: they would be gone for good. Git is asked only if something is
    /// there at all, which is seldom.
    pub(crate) fn ignored_in_the_way(
        &self,
        from: &str,
        to: &str,
        index: &str,
    ) -> Result<Vec<String>> {
        let mut there = BTreeSet::new();
        // What cannot be asked about by name counts as in the way: it is
        // not known to be safe to write over, and it is somebody's file.
        let mut odd = vec![];
        for path in self.git.added(from, to)? {
            // The first thing on the way to the path that is not a
            // directory; or, where the path itself is a directory here, all
            // that is in it.
            let mut at = String::new();
            for part in path.split('/') {
                if !at.is_empty() {
                    at.push('/');
                }
                at.push_str(part);
                match fs::symlink_metadata(self.root.join(&at)) {
                    Ok(found) if !found.is_dir() => {
                        there.insert(at);
                        break;
                    }
                    Ok(_) if at.len() == path.len() => {
                        files_below(&self.root, &at, &mut there, &mut odd)
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        if there.is_empty() {
            return Ok(odd);
        }
        // Of those, the ones git does not track and ignores: it tells.
        let asked: String = there.iter().map(|path| format!("{path}\0")).collect();
        let ask = ["check-ignore", "--stdin", "-z"];
        let env = [("GIT_INDEX_FILE", index)];
        let out = self.git.exec(&ask, &env, Some(&asked))?;
        let named = || out.stdout.split('\0').filter(|path| !path.is_empty());
        match out.code {
            0 => Ok(named().map(str::to_string).chain(odd).collect()),
            1 => Ok(odd),
            _ => err(
                "git",
                format!("git check-ignore 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Git moves it: it reads where the branch is while it holds the lock
    /// (see `Git::update_ref`), and writes the line kept of the move.
    /// Returns `Ok(false)` when a concurrent git operation moved the ref or
    /// held its lock (caller retries against the new HEAD).
    pub(super) fn move_head(&self, branch: Option<&str>, to: &str, from: &str) -> Result<bool> {
        if to == from {
            return Ok(true);
        }
        let target = branch.unwrap_or("HEAD");
        if self.git.move_ref_or_head(target, to, from, "aigit sync")? {
            self.at
                .replace(Some((to.to_string(), branch.map(str::to_string))));
            return Ok(true);
        }
        self.at.replace(None);
        Ok(false)
    }

    fn reset_index(&self, tree: &str) -> Result<bool> {
        let out = self.git.exec(&["read-tree", "--reset", tree], &[], None)?;
        if out.code == 0 {
            return Ok(true);
        }
        if out.stderr.contains("index.lock") || out.stderr.contains("Unable to create") {
            return Ok(false);
        }
        err("git", format!("git read-tree 失败：{}", out.stderr.trim()))
    }

    /// The files contain `main` now; HEAD is yet to say so (`finalize`).
    pub(super) fn merging_in(&mut self, main: String) -> Result<()> {
        let head = self.head()?;
        self.state.merging = Some(Merging { main, head });
        Ok(())
    }

    /// The files are based on `merging.main` now; make history say the same.
    /// `tree` is what the files contain.
    pub(super) fn finalize(&mut self, store: &Store, tree: &str) -> Result<()> {
        self.finalize_with(store, tree, true)
    }

    pub(super) fn finalize_with(
        &mut self,
        store: &Store,
        tree: &str,
        note_main_branch: bool,
    ) -> Result<()> {
        let Some(m) = self.state.merging.clone() else {
            return Ok(());
        };
        if !self.state.unresolved.is_empty() {
            return Ok(());
        }
        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // HEAD and git's index are about to be moved. Ask where HEAD is now,
            // not where it was when this command first looked: someone may have
            // committed or switched branches here since.
            self.at.replace(None);
            let head = self.head()?;
            if !store.git.is_ancestor(&m.head, &head)? {
                self.state.merging = None;
                return self.save();
            }
            let main = &m.main;
            let branch = self.branch()?;
            // Where the two histories meet says which of them contains the other.
            let fork = store.git.merge_base(&head, main)?;
            if fork.as_deref() == Some(main.as_str()) {
                // HEAD already contains that commit: an earlier run moved HEAD
                // and died before it could clear the record.
                if note_main_branch && head == *main {
                    mirror::note_branch_moved(store, branch.as_deref(), &head)?;
                }
                self.state.merging = None;
                return self.save();
            }
            let new_head = if fork.as_deref() == Some(head.as_str()) {
                main.clone()
            } else {
                // The directory has commits of its own: join them with main. What
                // was committed stays committed, what was not stays uncommitted.
                let fork = fork
                    .ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))?;
                let (fork, ours, theirs) = (
                    store.git.tree_of(&fork)?,
                    store.git.tree_of(&head)?,
                    store.git.tree_of(main)?,
                );
                let committed = store.merge3(&fork, &ours, &theirs)?;
                let joined = if committed.clean() {
                    committed.tree
                } else {
                    tree.to_string()
                };
                let message = format!("aigit: 并入主干 {}\n", &main[..main.len().min(12)]);
                store
                    .git
                    .commit_tree(&joined, &[&head, main], &message, &self.ident(), now())?
            };
            // git's index first, HEAD second. Stopped in between, the record is
            // still there and the next run does both again. The other order could
            // leave an index that describes the old HEAD under the new one.
            let new_tree = store.git.tree_of(&new_head)?;
            if store.git.tree_of(&head)? != new_tree && !self.reset_index(&new_tree)? {
                continue;
            }
            failpoint("merge_index");
            if attempt == 0 {
                test_pause("finalize_move_head");
            }
            if !self.move_head(branch.as_deref(), &new_head, &head)? {
                continue;
            }
            failpoint("merge_head");
            if note_main_branch {
                mirror::note_branch_moved(store, branch.as_deref(), &new_head)?;
            }
            self.state.merging = None;
            return self.save();
        }
        err(
            "busy",
            "这个目录里有别的 git 操作正在更新引用或索引，稍后再试",
        )
    }
}
