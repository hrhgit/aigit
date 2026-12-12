//! Unified worktree snapshot entry point (`snapshot_scope`), atomic temporary
//! private index (`TempIndex`), and newly-ignored cleanup (W14).
use super::WorkDir;
use super::real_index::IgnoredCache;
use super::state::STATE;
use crate::center::Center;
use aigit_core::error::{Result, err};
use aigit_core::platform::failpoint;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

pub(super) const INDEX: &str = "aigit-index";

/// What a snapshot scans.
pub(super) enum SnapshotScope<'a> {
    /// Full worktree scan (`sync`, `abandon`, `publish` without `--path`).
    Full,
    /// User-supplied `--path` arguments (`publish --path ...`).
    UserPaths {
        paths: &'a [PathBuf],
        current_dir: &'a Path,
        base: &'a str,
        head: &'a str,
    },
    /// Known repo-relative paths written by `followCommand` (`follow.rs`).
    Named(&'a [String]),
}

/// Result of `WorkDir::snapshot_scope`.
pub(super) struct Snapshot {
    pub tree: String,
    pub mode: &'static str,
}

/// Copy `src` to `dst` preserving its modification timestamp so git's
/// second-granularity racy-git stat check remains accurate.
fn copy_preserving_mtime(src: &Path, dst: &Path) -> std::io::Result<()> {
    let modified = fs::metadata(src)?.modified()?;
    fs::copy(src, dst)?;
    let copied = File::options().write(true).open(dst)?;
    copied.set_modified(modified)
}

/// Scoped temporary private index (`aigit-index.tmp.<pid>`).
/// Atomically renames onto `aigit-index` only after the snapshot succeeds and
/// the worktree is verified live; cleans itself up on drop otherwise so no
/// half-written or mid-unmount index is ever left behind.
struct TempIndex {
    final_path: PathBuf,
    tmp_path: PathBuf,
    had_private: bool,
    committed: bool,
}

impl TempIndex {
    fn prepare(gitdir: &Path) -> Self {
        let final_path = gitdir.join(INDEX);
        let tmp_path = gitdir.join(format!("{INDEX}.tmp.{}", std::process::id()));
        let _ = fs::remove_file(&tmp_path);
        let _ = fs::remove_file(format!("{}.lock", tmp_path.display()));
        let _ = fs::remove_file(gitdir.join(format!("{INDEX}.lock")));
        let had_private = final_path.is_file();
        let seed = if had_private {
            final_path.as_path()
        } else {
            &gitdir.join("index")
        };
        if seed.is_file() && copy_preserving_mtime(seed, &tmp_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        Self {
            final_path,
            tmp_path,
            had_private,
            committed: false,
        }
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
            let _ = fs::remove_file(&self.tmp_path);
            let _ = fs::remove_file(format!("{}.lock", self.tmp_path.display()));
        }
    }
}

/// Run `op`; if it fails and the worktree vanished mid-command, report
/// `worktree_missing` instead of a generic git error.
pub(super) fn check_wt_on_err<T>(wd: &WorkDir, res: Result<T>) -> Result<T> {
    match res {
        Ok(v) => {
            wd.ensure_worktree()?;
            Ok(v)
        }
        Err(e) => {
            wd.ensure_worktree()?;
            Err(e)
        }
    }
}

impl WorkDir {
    pub(super) fn clear_index_snapshot(&mut self) -> Result<()> {
        if self.state.index.clear() && self.gitdir.join(STATE).is_file() {
            self.save()?;
        }
        Ok(())
    }

    fn index_trusted(&self, base: &str, head: &str) -> bool {
        let Some(trust) = self.state.index.get() else {
            return false;
        };
        self.state.change.is_some()
            && self.state.last_version.is_some()
            && self.state.last_tree.as_deref() == Some(trust.tree.as_str())
            && self.state.last_base.as_deref() == Some(base)
            && trust.head == head
            && trust.base == base
            && self.gitdir.join(INDEX).is_file()
    }

    /// Reject `--path` arguments that point directly to an entire git-ignored
    /// directory instead of silently falling back to a full scan (W14 #2).
    fn reject_ignored_dirs(&self, specs: &[(Vec<u8>, PathBuf)]) -> Result<()> {
        let dir_specs: Vec<&[u8]> = specs
            .iter()
            .filter(|(bytes, rel)| {
                bytes.as_slice() != b"."
                    && fs::symlink_metadata(self.root.join(rel))
                        .is_ok_and(|m| m.file_type().is_dir())
            })
            .map(|(bytes, _)| bytes.as_slice())
            .collect();
        if dir_specs.is_empty() {
            return Ok(());
        }
        let mut input = Vec::new();
        for spec in &dir_specs {
            input.extend_from_slice(spec);
            input.push(0);
        }
        let out = self
            .git
            .exec_input(&["check-ignore", "-z", "--stdin"], &[], Some(&input))?;
        self.ensure_worktree()?;
        if out.code == 0 && !out.stdout.is_empty() {
            let first = out.stdout.split('\0').find(|s| !s.is_empty()).unwrap_or("");
            return err("path", format!("路径指向被 git 忽略的目录：{first}"));
        }
        Ok(())
    }

    /// Single snapshot entry point for full scans, `--path` scans, and
    /// `followCommand` named-path verification (W14).
    pub(super) fn snapshot_scope(
        &mut self,
        center: &Center,
        scope: SnapshotScope<'_>,
    ) -> Result<Snapshot> {
        self.ensure_worktree()?;
        self.check_no_pending_write(center)?;
        match scope {
            SnapshotScope::Full => {
                let tree = self
                    .run_snapshot(None, Some("publish_full_index"))?
                    .unwrap();
                Ok(Snapshot { tree, mode: "full" })
            }
            SnapshotScope::Named(paths) => {
                let raw: Vec<Vec<u8>> = paths.iter().map(|p| p.as_bytes().to_vec()).collect();
                if let Some(tree) = self.run_snapshot(Some(&raw), None)? {
                    return Ok(Snapshot {
                        tree,
                        mode: "paths",
                    });
                }
                let tree = self.run_snapshot(None, None)?.unwrap();
                Ok(Snapshot { tree, mode: "full" })
            }
            SnapshotScope::UserPaths {
                paths,
                current_dir,
                base,
                head,
            } => {
                let specs = self.pathspecs(center, paths, current_dir)?;
                self.reject_ignored_dirs(&specs)?;
                let rules = [".gitignore", ".gitattributes"];
                let touches_rules = specs.iter().any(|(_, rel)| {
                    rel.components().any(|part| {
                        matches!(part, Component::Normal(name)
                            if rules.iter().any(|r| name.eq_ignore_ascii_case(r)))
                    })
                });
                if !touches_rules
                    && self.index_trusted(base, head)
                    && let Some(prev_tree) = self.state.last_tree.clone()
                {
                    if specs.iter().any(|(b, _)| b.as_slice() == b".") {
                        let tree = self
                            .run_snapshot(None, Some("publish_paths_index"))?
                            .unwrap();
                        return Ok(Snapshot {
                            tree,
                            mode: "paths",
                        });
                    }
                    if let Some(tree) =
                        self.snapshot_tree_paths(&prev_tree, &specs, Some("publish_paths_index"))?
                    {
                        return Ok(Snapshot {
                            tree,
                            mode: "paths",
                        });
                    }
                }
                let tree = self
                    .run_snapshot(None, Some("publish_full_index"))?
                    .unwrap();
                Ok(Snapshot { tree, mode: "full" })
            }
        }
    }

    /// Convenience wrapper for full worktree snapshot.
    pub(crate) fn snapshot(&mut self, center: &Center) -> Result<String> {
        Ok(self.snapshot_scope(center, SnapshotScope::Full)?.tree)
    }

    fn build_full_temp_index(&self) -> Result<(TempIndex, String, Option<Option<String>>)> {
        let tmp = TempIndex::prepare(&self.gitdir);
        let index = tmp.tmp_path.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        check_wt_on_err(self, self.git.run_env(&["add", "-A"], &env, None))?;
        let synced = check_wt_on_err(self, self.sync_real_ignored(&index, tmp.had_private))?;
        check_wt_on_err(self, self.drop_newly_ignored(&index, None, synced.cache))?;
        let tree = check_wt_on_err(self, self.git.write_tree(&index))?;
        Ok((tmp, tree, synced.next_stamp))
    }

    /// Compute the current full worktree tree without updating `aigit-index` or
    /// invalidating private-index trust (for read-only cleanliness checks).
    pub(crate) fn peek_tree(&mut self, center: &Center) -> Result<String> {
        self.ensure_worktree()?;
        self.check_no_pending_write(center)?;
        let (_tmp, tree, _) = self.build_full_temp_index()?;
        Ok(tree)
    }

    /// Execute one atomic snapshot pass into a `TempIndex`.
    /// Returns `Ok(None)` only when a scoped `git add -A` exited non-zero on a
    /// live worktree so the caller may fall back to a full scan.
    fn run_snapshot(
        &mut self,
        scoped: Option<&[Vec<u8>]>,
        fp: Option<&str>,
    ) -> Result<Option<String>> {
        self.clear_index_snapshot()?;
        let (tmp, tree, next_stamp) = match scoped {
            None => self.build_full_temp_index()?,
            Some(specs) => {
                let tmp = TempIndex::prepare(&self.gitdir);
                let index = tmp.tmp_path.to_string_lossy().into_owned();
                let env = [("GIT_INDEX_FILE", index.as_str())];
                let input: Vec<u8> = specs
                    .iter()
                    .flat_map(|p| p.iter().copied().chain([0]))
                    .collect();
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
                (tmp, tree, None)
            }
        };
        tmp.commit()?;
        if let Some(stamp) = next_stamp
            && self.state.real_index_stamp != stamp
        {
            self.state.real_index_stamp = stamp;
            self.state_dirty.set(true);
        }
        if let Some(name) = fp {
            failpoint(name);
        }
        Ok(Some(tree))
    }

    /// Prune newly ignored cached entries for scoped paths (both directories
    /// and single files, fixing W14 #1). Non-directory UTF-8 files that are
    /// tracked in `HEAD` cannot be dropped by `drop_newly_ignored` and are
    /// filtered out in-process so tracked single-file `publish --path` starts
    /// zero extra git subprocesses.
    fn drop_newly_ignored_scoped(&self, index: &str, specs: &[Vec<u8>]) -> Result<()> {
        let touches_rules = specs.iter().any(|s| {
            let base = s.rsplit(|&b| b == b'/').next().unwrap_or(s);
            base.eq_ignore_ascii_case(b".gitignore") || base.eq_ignore_ascii_case(b".gitattributes")
        });
        if specs.iter().any(|s| s.as_slice() == b".") || touches_rules {
            return self.drop_newly_ignored(index, None, None);
        }
        let mut must_check: Vec<Vec<u8>> = Vec::new();
        let mut utf8_files: Vec<&str> = Vec::new();
        for spec in specs {
            let Ok(s) = std::str::from_utf8(spec) else {
                must_check.push(spec.clone());
                continue;
            };
            if fs::symlink_metadata(self.root.join(s)).is_ok_and(|m| m.file_type().is_dir()) {
                must_check.push(spec.clone());
            } else {
                utf8_files.push(s);
            }
        }
        if !utf8_files.is_empty() {
            let in_head = self.head_paths_present(&utf8_files)?;
            for file in utf8_files {
                if !in_head.contains(file) {
                    must_check.push(file.as_bytes().to_vec());
                }
            }
        }
        if must_check.is_empty() {
            return Ok(());
        }
        self.drop_newly_ignored(index, Some(&must_check), None)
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

    pub(super) fn cached_ignored(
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

    pub(super) fn head_opt(&self) -> Result<Option<String>> {
        match self.head() {
            Ok(head) => Ok(Some(head)),
            Err(e) if e.code == "no_head" => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) fn head_paths_present(&self, candidates: &[&str]) -> Result<BTreeSet<String>> {
        let Some(head) = self.head_opt()? else {
            return Ok(BTreeSet::new());
        };
        self.git.tree_paths_present(&head, candidates)
    }

    pub(super) fn head_raw_paths_present(&self) -> Result<BTreeSet<Vec<u8>>> {
        let Some(head) = self.head_opt()? else {
            return Ok(BTreeSet::new());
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

    /// Drop paths from the private index that now match ignore rules, unless
    /// still tracked in `HEAD` or the user's real index (`git add -f`).
    fn drop_newly_ignored(
        &self,
        index: &str,
        scope: Option<&[Vec<u8>]>,
        prefetched: Option<IgnoredCache>,
    ) -> Result<()> {
        let env = [("GIT_INDEX_FILE", index)];
        let (ignored, cached_real) = match prefetched {
            Some(IgnoredCache {
                tmp_ignored,
                real_ignored,
            }) => {
                let ignored = match tmp_ignored {
                    Some(list) => list,
                    None => self.cached_ignored(&env, scope)?,
                };
                (ignored, real_ignored)
            }
            None => (self.cached_ignored(&env, scope)?, None),
        };
        if ignored.is_empty() {
            return Ok(());
        }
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
        let in_real: BTreeSet<Vec<u8>> = match cached_real {
            Some(set) => set,
            None => self.cached_ignored(&[], scope)?.into_iter().collect(),
        };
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
}
