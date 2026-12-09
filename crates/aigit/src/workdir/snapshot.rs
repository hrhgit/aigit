//! The private index (`aigit-index`), full/path-scoped/named snapshots, and base lookup.
use super::WorkDir;
use super::paths::has_markers;
use super::state::STATE;
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{MAIN, Store, failpoint};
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
        if self.state.index.clear() && self.gitdir.join(STATE).is_file() {
            self.save()?;
        }
        Ok(())
    }

    /// If the worktree vanished while `git add` was scanning it, drop `aigit-index`
    /// so bogus deletions recorded mid-unmount never persist once the worktree returns.
    fn verify_worktree_after_add(&self) -> Result<()> {
        if let Err(e) = self.ensure_worktree() {
            let _ = fs::remove_file(self.gitdir.join(INDEX));
            return Err(e);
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
        self.ensure_worktree()?;
        let paths = self.pathspecs(paths, current_dir)?;
        let rules = [".gitignore", ".gitattributes"];
        let says_how = |part: Component| {
            let name = part.as_os_str();
            rules.iter().any(|r| name.eq_ignore_ascii_case(r))
        };
        if paths.iter().any(|(_, at)| at.components().any(says_how)) {
            return Ok(None);
        }
        let Some(trust) = self.state.index.get() else {
            return Ok(None);
        };
        if self.state.change.is_none()
            || self.state.last_version.is_none()
            || self.state.last_tree.as_deref() != Some(trust.tree.as_str())
            || self.state.last_base.as_deref() != Some(base)
            || trust.head != head
            || trust.base != base
        {
            return Ok(None);
        }

        if !self.gitdir.join(INDEX).is_file() {
            return Ok(None);
        }
        let dir_specs: Vec<Vec<u8>> = paths
            .iter()
            .filter(|(bytes, rel)| {
                bytes == b"."
                    || fs::symlink_metadata(self.root.join(rel))
                        .is_ok_and(|m| m.file_type().is_dir())
            })
            .map(|(bytes, _)| bytes.clone())
            .collect();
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
        let out = self.git.exec_input(&add, &env, Some(&input))?;
        self.verify_worktree_after_add()?;
        if out.code != 0 {
            return Ok(None);
        }
        // Directory pathspecs (including `.`) may contain a new/edited `.gitignore`
        // (even one that is itself ignored), or follow changes in a parent `.gitignore`,
        // `.git/info/exclude`, `core.excludesFile`, or `git rm --cached`: prune newly
        // ignored cached entries under those directories before writing the tree.
        // Pure file pathspecs skip this and start no extra git process.
        if !dir_specs.is_empty() {
            self.drop_newly_ignored(&index, Some(&dir_specs))?;
            self.verify_worktree_after_add()?;
        }
        failpoint("publish_paths_index");
        Ok(Some(self.git.write_tree(&index)?))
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
            && self.state.index.set(tree, head, base)
        {
            return self.save();
        }
        Ok(())
    }

    /// Paths cached in the index given by `env` (or git's real index when empty)
    /// that match standard ignore rules (`.gitignore`, `.git/info/exclude`, etc.).
    /// Kept as raw bytes so non-UTF-8 untracked entries can still be cleaned up
    /// after being ignored instead of deadlocking.
    fn cached_ignored(
        &self,
        env: &[(&str, &str)],
        scope: Option<&[Vec<u8>]>,
    ) -> Result<Vec<Vec<u8>>> {
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ];
        let utf8_scope: Option<Vec<&str>> = scope.and_then(|dirs| {
            if dirs.iter().any(|d| d == b".") {
                return Some(vec![]);
            }
            let strs: Option<Vec<&str>> =
                dirs.iter().map(|d| std::str::from_utf8(d).ok()).collect();
            let strs = strs?;
            let total: usize = strs.iter().map(|s| s.len() + 1).sum();
            (total < 16_000).then_some(strs)
        });
        let filter = if let Some(dirs) = &utf8_scope {
            if !dirs.is_empty() {
                args.push("--");
                args.extend(dirs.iter().copied());
            }
            None
        } else {
            scope
        };
        let out = self.git.exec_bytes(&args, env, None)?;
        if out.code != 0 {
            return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
        }
        let mut paths: Vec<Vec<u8>> = out
            .stdout
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        if let Some(dirs) = filter {
            paths.retain(|p| {
                dirs.iter().any(|d| {
                    d == b"."
                        || p.as_slice() == d.as_slice()
                        || (p.starts_with(d) && p.get(d.len()) == Some(&b'/'))
                })
            });
        }
        Ok(paths)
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

    /// Raw-byte paths present in `HEAD`, used only when a non-UTF-8 ignored
    /// candidate is not in git's real index.
    fn head_raw_paths_present(&self) -> Result<BTreeSet<Vec<u8>>> {
        let head = match self.head() {
            Ok(head) => head,
            Err(e) if e.code == "no_head" => return Ok(BTreeSet::new()),
            Err(e) => return Err(e),
        };
        let out = self
            .git
            .exec_bytes(&["ls-tree", "-r", "--name-only", "-z", &head], &[], None)?;
        if out.code != 0 {
            return err("git", format!("git ls-tree 失败：{}", out.stderr.trim()));
        }
        Ok(out
            .stdout
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    /// Drop paths from the private index that now match ignore rules (e.g.
    /// added to `.gitignore` or `git rm --cached`), unless still tracked in
    /// `HEAD` or the user's real index (`git add -f`). When `scope` is `Some`,
    /// checks only cached entries under those directories.
    fn drop_newly_ignored(&self, index: &str, scope: Option<&[Vec<u8>]>) -> Result<()> {
        let env = [("GIT_INDEX_FILE", index)];
        let ignored = self.cached_ignored(&env, scope)?;
        if ignored.is_empty() {
            return Ok(());
        }
        // Check `HEAD` first (in-process `gix`, zero subprocesses): repositories with
        // committed UTF-8 files matching `.gitignore` short-circuit without a second `git ls-files`.
        let utf8_all: Vec<&str> = ignored
            .iter()
            .filter_map(|p| std::str::from_utf8(p).ok())
            .collect();
        let in_head = self.head_paths_present(&utf8_all)?;
        let candidates: Vec<&[u8]> = ignored
            .iter()
            .map(Vec::as_slice)
            .filter(|p| !std::str::from_utf8(p).is_ok_and(|s| in_head.contains(s)))
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let in_real: BTreeSet<Vec<u8>> = self.cached_ignored(&[], scope)?.into_iter().collect();
        let remaining: Vec<&[u8]> = candidates
            .into_iter()
            .filter(|p| !in_real.contains(*p))
            .collect();
        if remaining.is_empty() {
            return Ok(());
        }
        let head_raw = if remaining.iter().any(|p| std::str::from_utf8(p).is_err()) {
            Some(self.head_raw_paths_present()?)
        } else {
            None
        };
        let mut input = Vec::new();
        for path in remaining {
            if head_raw.as_ref().is_some_and(|h| h.contains(path)) {
                continue;
            }
            input.extend_from_slice(path);
            input.push(0);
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
        self.ensure_worktree()?;
        self.clear_index_snapshot()?;
        let index = self.private_index()?;
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let added = self.git.run_env(&["add", "-A"], &env, None);
        self.verify_worktree_after_add()?;
        added?;
        self.drop_newly_ignored(&index, None)?;
        self.verify_worktree_after_add()?;
        failpoint("publish_full_index");
        self.git.write_tree(&index)
    }

    /// The same, when only `paths` can have changed since the last one (a
    /// program from outside was asked to write just these, `follow.rs`):
    /// only they are read again. A full one if git will not.
    pub(super) fn snapshot_named(&mut self, paths: &[String]) -> Result<String> {
        self.ensure_worktree()?;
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
        let out = self.git.exec_input(&add, &env, Some(&input))?;
        self.verify_worktree_after_add()?;
        if out.code != 0 {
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
            if matches!(
                super::worktree::locate_at(&self.git, &self.root, &self.gitdir),
                super::worktree::Location::Live { .. }
            ) {
                self.state.merging = None; // HEAD was moved elsewhere: that merge is gone
                let mut left = vec![];
                for p in &self.state.unresolved {
                    if has_markers(&self.root.join(p)).unwrap_or(true) {
                        left.push(p.clone());
                    }
                }
                self.state.unresolved = left;
                self.save()?;
            }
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
}
