//! The private index, snapshots, applying merged trees to files, and moving HEAD.
use super::WorkDir;
use super::paths::{files_below, has_markers, test_edit};
use super::state::{Merging, STATE};
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{MAIN, Store, failpoint, now, test_pause};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

pub(super) const INDEX: &str = "aigit-index";

/// Start our own index as a copy of git's, to inherit what it knows about
/// unchanged files so they are not all read again. From then on our index is
/// kept and only git writes it.
///
/// The copy must carry the time of the original. Git compares file times by
/// the second; a file changed within the second its index was written, without
/// changing size, is told apart only because the index is no newer than the
/// file. A copy with a fresh time would hide exactly those edits.
fn seed_index(real: &Path, index: &Path) {
    let copy = || -> std::io::Result<()> {
        let modified = fs::metadata(real)?.modified()?;
        let tmp = index.with_extension("tmp");
        fs::copy(real, &tmp)?;
        let copied = File::options().write(true).open(&tmp)?;
        copied.set_modified(modified)?;
        fs::rename(&tmp, index)
    };
    if copy().is_err() {
        let _ = fs::remove_file(index); // without it git reads every file once: slower, never wrong
    }
}

impl WorkDir {
    fn clear_index_snapshot(&mut self) -> Result<()> {
        let s = &mut self.state;
        // All three taken (`|`, not `||`); saved only if there was one.
        let had = s.index_tree.take().is_some()
            | s.index_head.take().is_some()
            | s.index_base.take().is_some();
        if had && self.gitdir.join(STATE).is_file() {
            self.save()?;
        }
        Ok(())
    }

    fn private_index(&self) -> Result<String> {
        let index = self.gitdir.join(INDEX);
        let _ = fs::remove_file(self.gitdir.join(format!("{INDEX}.lock")));
        if !index.is_file() {
            seed_index(&self.gitdir.join("index"), &index);
        }
        Ok(index.to_string_lossy().into_owned())
    }

    /// Use named paths only when the private index still describes the last
    /// version this directory recorded on the same base and HEAD.
    pub(super) fn snapshot_paths(
        &mut self,
        paths: &[PathBuf],
        current_dir: &Path,
        base: &str,
        head: &str,
    ) -> Result<Option<String>> {
        let paths = self.pathspecs(paths, current_dir)?;
        let rules = [".gitignore", ".gitattributes"];
        let says_how = |part: Component| {
            let name = part.as_os_str();
            rules.iter().any(|r| name.eq_ignore_ascii_case(r))
        };
        if paths.iter().any(|(_, at)| at.components().any(says_how)) {
            return Ok(None);
        }
        let Some(tree) = self.state.index_tree.as_deref() else {
            return Ok(None);
        };
        let prev_tree = tree.to_string();
        if self.state.change.is_none()
            || self.state.last_version.is_none()
            || self.state.last_tree.as_deref() != Some(tree)
            || self.state.last_base.as_deref() != Some(base)
            || self.state.index_head.as_deref() != Some(head)
            || self.state.index_base.as_deref() != Some(base)
        {
            return Ok(None);
        }

        if !self.gitdir.join(INDEX).is_file() {
            return Ok(None);
        }
        let index = self.private_index()?;
        self.clear_index_snapshot()?;
        // Each path as git spells it, and a NUL after it.
        let input: Vec<u8> = paths
            .into_iter()
            .flat_map(|(path, _)| path.into_iter().chain([0]))
            .collect();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let add = [
            "--literal-pathspecs",
            "add",
            "-A",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        if self.git.exec_input(&add, &env, Some(&input))?.code != 0 {
            return Ok(None);
        }
        failpoint("publish_paths_index");
        let new_tree = self.git.write_tree(&index)?;
        // A directory pathspec (including `.`) may have added, edited, or
        // removed a `.gitignore`/`.gitattributes` inside it: fall back to a
        // full scan so newly ignored or re-attributed files are handled.
        if new_tree != prev_tree
            && self
                .git
                .changed_paths(&prev_tree, &new_tree)?
                .iter()
                .any(|p| Path::new(p).components().any(says_how))
        {
            return Ok(None);
        }
        Ok(Some(new_tree))
    }

    pub(super) fn remember_index_snapshot(
        &mut self,
        tree: &str,
        head: &str,
        base: &str,
    ) -> Result<()> {
        if self.state.change.is_some()
            && self.state.last_version.is_some()
            && self.state.last_tree.as_deref() == Some(tree)
        {
            if self.state.index_tree.as_deref() == Some(tree)
                && self.state.index_head.as_deref() == Some(head)
                && self.state.index_base.as_deref() == Some(base)
            {
                return Ok(());
            }
            self.state.index_tree = Some(tree.to_string());
            self.state.index_head = Some(head.to_string());
            self.state.index_base = Some(base.to_string());
            return self.save();
        }
        Ok(())
    }

    /// Paths cached in the index given by `env` (or git's real index when empty)
    /// that match standard ignore rules (`.gitignore`, `.git/info/exclude`, etc.).
    fn cached_ignored(&self, env: &[(&str, &str)]) -> Result<Vec<String>> {
        let out = self.git.exec(
            &[
                "ls-files",
                "-z",
                "--cached",
                "--ignored",
                "--exclude-standard",
            ],
            env,
            None,
        )?;
        if out.code != 0 {
            return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
        }
        if !out.text {
            return err(
                "path",
                "aigit 现在不支持不是 UTF-8 的文件名：有这样名字的文件被改了。把它改个名字再试",
            );
        }
        Ok(out
            .stdout
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// Which of `candidates` exist in `HEAD`, or empty when `HEAD` has no
    /// commits yet. Checks only `candidates` instead of walking the whole tree.
    fn head_paths_present(&self, candidates: &[&str]) -> Result<BTreeSet<String>> {
        let head = match self.head() {
            Ok(head) => head,
            Err(e) if e.code == "no_head" => return Ok(BTreeSet::new()),
            Err(e) => return Err(e),
        };
        self.git.tree_paths_present(&head, candidates)
    }

    /// Drop paths from the private index that now match ignore rules (e.g.
    /// added to `.gitignore` or `git rm --cached`), unless still tracked in
    /// `HEAD` or the user's real index (`git add -f`).
    fn drop_newly_ignored(&self, index: &str) -> Result<()> {
        let env = [("GIT_INDEX_FILE", index)];
        let ignored = self.cached_ignored(&env)?;
        if ignored.is_empty() {
            return Ok(());
        }
        // Check `HEAD` first (in-process `gix`, zero subprocesses): repositories with
        // committed files matching `.gitignore` short-circuit without a second `git ls-files`.
        let all: Vec<&str> = ignored.iter().map(String::as_str).collect();
        let in_head = self.head_paths_present(&all)?;
        let candidates: Vec<&str> = all.into_iter().filter(|p| !in_head.contains(*p)).collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let in_real: BTreeSet<String> = self.cached_ignored(&[])?.into_iter().collect();
        let mut input = Vec::new();
        for path in candidates {
            if !in_real.contains(path) {
                input.extend_from_slice(path.as_bytes());
                input.push(0);
            }
        }
        if input.is_empty() {
            return Ok(());
        }
        let args = ["update-index", "--force-remove", "-z", "--stdin"];
        let out = self.git.exec_input(&args, &env, Some(&input))?;
        if out.code != 0 {
            return err(
                "git",
                format!("git update-index 失败：{}", out.stderr.trim()),
            );
        }
        Ok(())
    }

    /// Everything in the directory as a tree: committed or not, staged or not,
    /// ignoring what `.gitignore` says to ignore. The user's index is not touched.
    pub(super) fn snapshot(&mut self) -> Result<String> {
        self.clear_index_snapshot()?;
        let index = self.private_index()?;
        let env = [("GIT_INDEX_FILE", index.as_str())];
        self.git.run_env(&["add", "-A"], &env, None)?;
        self.drop_newly_ignored(&index)?;
        failpoint("publish_full_index");
        self.git.write_tree(&index)
    }

    /// The same, when only `paths` can have changed since the last one (a
    /// program from outside was asked to write just these, `follow.rs`):
    /// only they are read again. A full one if git will not.
    pub(super) fn snapshot_named(&mut self, paths: &[String]) -> Result<String> {
        self.clear_index_snapshot()?;
        let index = self.private_index()?;
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
        let add = [
            "--literal-pathspecs",
            "add",
            "-A",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        if self.git.exec_input(&add, &env, Some(&input))?.code != 0 {
            return self.snapshot();
        }
        self.git.write_tree(&index)
    }

    /// The commit on main that the files are based on.
    pub(super) fn base(&mut self, store: &Store) -> Result<String> {
        let head = self.head()?;
        if let Some(m) = &self.state.merging {
            if store.git.is_ancestor(&m.head, &head)? {
                return Ok(m.main.clone());
            }
            self.state.merging = None; // HEAD was moved elsewhere: that merge is gone
            self.state
                .unresolved
                .retain(|p| has_markers(&self.root.join(p)));
            self.save()?;
        }
        let main = store
            .git
            .ref_commit(MAIN)?
            .ok_or_else(|| Error::new("no_main", "主干不存在"))?;
        store
            .git
            .merge_base(&head, &main)?
            .ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))
    }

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
        let note = "aigit sync";
        let target = branch.unwrap_or("HEAD");
        let out = self.git.exec(
            &["update-ref", "--no-deref", "-m", note, target, to, from],
            &[],
            None,
        )?;
        if out.code == 0 {
            self.at
                .replace(Some((to.to_string(), branch.map(str::to_string))));
            return Ok(true);
        }
        self.at.replace(None);
        let moved = self.head().ok().as_deref() != Some(from);
        let locked =
            out.stderr.contains("cannot lock ref") || out.stderr.contains("Unable to create");
        if moved || locked {
            return Ok(false);
        }
        err("git", format!("git update-ref 失败：{}", out.stderr.trim()))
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
                    crate::mirror::note_branch_moved(store, branch.as_deref(), &head)?;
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
                crate::mirror::note_branch_moved(store, branch.as_deref(), &new_head)?;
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
