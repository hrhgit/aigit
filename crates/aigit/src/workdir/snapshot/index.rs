//! Private snapshot index (`aigit-index`), atomic temporary index (`TempIndex`),
//! staged read-only-until-commit handle (`StagedSnapshot`), and trust-slot
//! management.
use super::Snapshot;
use super::ignore::pack_nul_paths;
use super::walk::check_wt_on_err;
use crate::workdir::WorkDir;
use crate::workdir::private_index;
use crate::workdir::state::STATE;
use crate::workdir::write::FollowSample;
use aigit_core::error::Result;
use aigit_core::platform::failpoint;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub(in crate::workdir) const INDEX: &str = "aigit-index";

/// Copy `src` to `dst` preserving its modification timestamp so git's
/// second-granularity racy-git stat check remains accurate.
fn copy_preserving_mtime(src: &Path, dst: &Path) -> std::io::Result<()> {
    let modified = fs::metadata(src)?.modified()?;
    fs::copy(src, dst)?;
    let copied = File::options().write(true).open(dst)?;
    copied.set_modified(modified)
}

/// Scoped temporary private index (`aigit-index.tmp.*`).
/// Atomically renames onto `aigit-index` only after the snapshot succeeds and
/// the worktree is verified live; cleans itself up on drop otherwise so no
/// half-written or mid-unmount index is ever left behind.
pub(in crate::workdir) struct TempIndex {
    final_path: PathBuf,
    tmp_path: PathBuf,
    had_private: bool,
    committed: bool,
}

impl TempIndex {
    fn prepare(gitdir: &Path, readonly: bool) -> Result<Self> {
        let final_path = gitdir.join(INDEX);
        let tmp_path = private_index::path(gitdir, "tmp")?;
        if !readonly {
            let _ = fs::remove_file(gitdir.join(format!("{INDEX}.lock")));
        }
        let had_private = if readonly {
            final_path.try_exists()?
        } else {
            final_path.is_file()
        };
        let seed = if had_private {
            final_path.as_path()
        } else {
            &gitdir.join("index")
        };
        let seed_present = if readonly {
            seed.try_exists()?
        } else {
            seed.is_file()
        };
        if seed_present && let Err(error) = copy_preserving_mtime(seed, &tmp_path) {
            let _ = fs::remove_file(&tmp_path);
            if readonly {
                return Err(error.into());
            }
        }
        Ok(Self {
            final_path,
            tmp_path,
            had_private,
            committed: false,
        })
    }

    pub(in crate::workdir) fn write_tree(&self, wd: &WorkDir) -> Result<String> {
        let index = self.tmp_path.to_string_lossy();
        check_wt_on_err(wd, wd.git.write_tree(&index))
    }

    pub(in crate::workdir) fn diff(
        &self,
        wd: &WorkDir,
        expected: &str,
    ) -> Result<Vec<crate::workdir::write::RawDiffEntry>> {
        let index = self.tmp_path.to_string_lossy();
        let env = [("GIT_INDEX_FILE", index.as_ref())];
        check_wt_on_err(
            wd,
            crate::workdir::write::diff_cached_index(&wd.git, expected, &env),
        )
    }

    fn commit(mut self) -> Result<()> {
        fs::rename(&self.tmp_path, &self.final_path)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        if !self.committed {
            private_index::remove(&self.tmp_path);
        }
    }
}

/// Uncommitted snapshot. An already verified private index needs no copy.
///
/// Dropping it cleans up the temp file without modifying `aigit-index` or
/// `state.index`. Calling `commit` re-verifies worktree liveness, clears
/// private-index trust, atomically installs `aigit-index`, and records the
/// refreshed real-index stamp.
pub(in crate::workdir) struct StagedSnapshot {
    tree: String,
    tmp: Option<TempIndex>,
    next_stamp: Option<Option<String>>,
}

impl StagedSnapshot {
    pub(in crate::workdir) fn tree(&self) -> &str {
        &self.tree
    }

    pub(super) fn into_tree(self) -> String {
        self.tree
    }

    pub(in crate::workdir) fn commit(self, wd: &mut WorkDir) -> Result<()> {
        self.commit_with_failpoint(wd, None).map(|_| ())
    }

    pub(super) fn commit_with_failpoint(
        self,
        wd: &mut WorkDir,
        fp: Option<&str>,
    ) -> Result<String> {
        wd.ensure_worktree()?;
        wd.clear_index_snapshot()?;
        if let Some(tmp) = self.tmp {
            tmp.commit()?;
        }
        if let Some(stamp) = self.next_stamp
            && wd.state.real_index_stamp != stamp
        {
            wd.state.real_index_stamp = stamp;
            wd.state_dirty.set(true);
        }
        if let Some(name) = fp {
            failpoint(name);
        }
        Ok(self.tree)
    }
}

impl WorkDir {
    /// Rebase a reused private index when its recorded worktree HEAD is stale.
    /// A stale index may retain file modes or entry types that the current Git
    /// configuration intentionally cannot infer from the filesystem.
    fn prepare_temp_index(&self, readonly: bool) -> Result<(TempIndex, bool)> {
        let temp = TempIndex::prepare(&self.gitdir, readonly)?;
        if !temp.had_private {
            return Ok((temp, false));
        }
        let Some(trust) = self.state.index.get() else {
            // An untrusted private index can still hold staged user changes
            // needed by recovery. Preserve the old seed behavior until a
            // trusted index proves that HEAD has moved since its snapshot.
            return Ok((temp, true));
        };
        let index = temp.tmp_path.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let head = self.head_opt()?;
        if let Some(head) = head.as_ref() {
            if trust.head == *head {
                return Ok((temp, true));
            }
            check_wt_on_err(
                self,
                self.git
                    .run_env(&["read-tree", "--reset", head], &env, None),
            )?;
        } else {
            check_wt_on_err(
                self,
                self.git.run_env(&["read-tree", "--empty"], &env, None),
            )?;
        }
        Ok((temp, false))
    }

    /// Remove the private snapshot index file if present (e.g. after a
    /// rejected publish left unpublishable entries in `aigit-index`).
    pub(in crate::workdir) fn drop_private_index(&self) {
        let _ = fs::remove_file(self.gitdir.join(INDEX));
    }

    pub(in crate::workdir) fn remember_index_snapshot(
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

    pub(super) fn clear_index_snapshot(&mut self) -> Result<()> {
        if self.state.index.clear() && self.gitdir.join(STATE).is_file() {
            self.save()?;
        }
        Ok(())
    }

    /// Return the trusted previous version tree OID when private-index trust
    /// still matches `(base, head)`, the active change has a recorded version,
    /// and `aigit-index` exists on disk.
    pub(super) fn trusted_prev_tree(&self, base: &str, head: &str) -> Option<String> {
        let trust = self.state.index.get()?;
        (self.state.change.is_some()
            && self.state.last_version.is_some()
            && self.state.last_tree.as_deref() == Some(trust.tree.as_str())
            && self.state.last_base.as_deref() == Some(base)
            && trust.head == head
            && trust.base == base
            && self.gitdir.join(INDEX).is_file())
        .then(|| trust.tree.clone())
    }

    pub(super) fn build_full_temp_index(&self) -> Result<StagedSnapshot> {
        let (tmp, next_stamp) = self.sample_full_index(false)?;
        self.full_snapshot(tmp, next_stamp)
    }

    /// When both indexes match HEAD and the files are clean, there are
    /// no real-only ignored entries to add or private-only entries to drop.
    /// Leave the stamp alone. The later checkout may replace the index.
    pub(in crate::workdir) fn stage_follow_snapshot(
        &mut self,
        center: &crate::center::Center,
        head: &str,
    ) -> Result<(StagedSnapshot, Option<FollowSample>)> {
        self.ensure_worktree()?;
        self.check_no_pending_write(center)?;
        let tree = self
            .git
            .has_library()
            .then(|| self.git.tree_of(head).ok())
            .flatten();
        let private = self.gitdir.join(INDEX);
        // The workdir lock owns this index. Do not reinstall identical
        // bytes. A stale trust record or leftover lock needs normal setup.
        if let Some(tree) = tree.as_ref()
            && self
                .state
                .index
                .get()
                .is_none_or(|trust| trust.head == head)
            && private.symlink_metadata().is_ok_and(|meta| meta.is_file())
            && matches!(
                self.gitdir.join(format!("{INDEX}.lock")).try_exists(),
                Ok(false)
            )
            && let Some(sample) = FollowSample::check(self, &private, tree)?
        {
            return Ok((
                StagedSnapshot {
                    tree: tree.clone(),
                    tmp: None,
                    next_stamp: None,
                },
                Some(sample),
            ));
        }
        let (tmp, reuse) = self.prepare_temp_index(false)?;
        // The first snapshot still needs to seed a missing private index.
        if !tmp.had_private
            && let Some(tree) = tree
            && let Some(sample) = FollowSample::check(self, &tmp.tmp_path, &tree)?
        {
            return Ok((
                StagedSnapshot {
                    tree,
                    tmp: Some(tmp),
                    next_stamp: None,
                },
                Some(sample),
            ));
        }
        let (tmp, next_stamp) = self.add_all(tmp, reuse)?;
        Ok((self.full_snapshot(tmp, next_stamp)?, None))
    }

    fn full_snapshot(
        &self,
        tmp: TempIndex,
        next_stamp: Option<Option<String>>,
    ) -> Result<StagedSnapshot> {
        let tree = tmp.write_tree(self)?;
        Ok(StagedSnapshot {
            tree,
            tmp: Some(tmp),
            next_stamp,
        })
    }

    pub(in crate::workdir) fn sample_full_index(
        &self,
        readonly: bool,
    ) -> Result<(TempIndex, Option<Option<String>>)> {
        self.ensure_worktree()?;
        let (tmp, reuse_private) = self.prepare_temp_index(readonly)?;
        self.add_all(tmp, reuse_private)
    }

    fn add_all(
        &self,
        tmp: TempIndex,
        reuse_private: bool,
    ) -> Result<(TempIndex, Option<Option<String>>)> {
        let index = tmp.tmp_path.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        check_wt_on_err(self, self.git.run_env(&["add", "-A"], &env, None))?;
        let synced = check_wt_on_err(self, self.sync_real_ignored(&index, reuse_private))?;
        check_wt_on_err(self, self.drop_newly_ignored(&index, None, synced.cache))?;
        Ok((tmp, synced.next_stamp))
    }

    /// Execute `SnapshotScope::Named` against `TempIndex`, falling back to a
    /// full private-index scan if scoped `git add -A` exits non-zero on a live
    /// worktree.
    pub(super) fn snapshot_named_index(&mut self, paths: &[String]) -> Result<Snapshot> {
        let raw: Vec<Vec<u8>> = paths.iter().map(|p| p.as_bytes().to_vec()).collect();
        if let Some(staged) = self.stage_named_temp_index(&raw)? {
            let tree = staged.commit_with_failpoint(self, None)?;
            return Ok(Snapshot {
                tree,
                mode: "paths",
            });
        }
        let tree = self
            .build_full_temp_index()?
            .commit_with_failpoint(self, None)?;
        Ok(Snapshot { tree, mode: "full" })
    }

    fn stage_named_temp_index(&self, specs: &[Vec<u8>]) -> Result<Option<StagedSnapshot>> {
        let (tmp, _) = self.prepare_temp_index(false)?;
        let index = tmp.tmp_path.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let input = pack_nul_paths(specs.iter().map(Vec::as_slice));
        let add = [
            "--literal-pathspecs",
            "add",
            "-A",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let out = check_wt_on_err(self, self.git.exec_input(&add, &env, Some(&input)))?;
        if out.code != 0 {
            return Ok(None);
        }
        check_wt_on_err(self, self.drop_newly_ignored_scoped(&index, specs))?;
        let tree = check_wt_on_err(self, self.git.write_tree(&index))?;
        Ok(Some(StagedSnapshot {
            tree,
            tmp: Some(tmp),
            next_stamp: None,
        }))
    }
}
