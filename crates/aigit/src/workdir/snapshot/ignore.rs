//! Unified ignore, `HEAD`-tracking, and raw git path-matching rules shared by
//! full snapshots, named snapshots, and direct path-scoped tree editing.
use super::walk::check_wt_on_err;
use crate::workdir::WorkDir;
use crate::workdir::real_index::IgnoredCache;
use aigit_core::TreeEditor;
use aigit_core::error::{Result, err};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;

pub(super) fn is_root_spec(raw: &[u8]) -> bool {
    raw == b"."
}

/// Whether any path component is `.gitignore` or `.gitattributes` (ASCII
/// case-insensitive, matching case-folding filesystems).
pub(super) fn is_rule_path(raw: &[u8]) -> bool {
    raw.split(|&b| b == b'/').any(|part| {
        part.eq_ignore_ascii_case(b".gitignore") || part.eq_ignore_ascii_case(b".gitattributes")
    })
}

pub(super) fn path_is_strictly_under(path: &[u8], dir: &[u8]) -> bool {
    path.starts_with(dir) && path.get(dir.len()) == Some(&b'/')
}

pub(super) fn path_is_or_under(path: &[u8], dir: &[u8]) -> bool {
    path == dir || path_is_strictly_under(path, dir)
}

pub(super) fn pack_nul_paths<'a>(paths: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p);
        input.push(0);
    }
    input
}

pub(super) fn parse_nul_paths(stdout: &[u8]) -> Vec<Vec<u8>> {
    stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

impl WorkDir {
    pub(super) fn head_opt(&self) -> Result<Option<String>> {
        match self.head() {
            Ok(head) => Ok(Some(head)),
            Err(e) if e.code == "no_head" => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn head_paths_present(&self, candidates: &[&str]) -> Result<BTreeSet<String>> {
        let Some(head) = self.head_opt()? else {
            return Ok(BTreeSet::new());
        };
        self.git.tree_paths_present(&head, candidates)
    }

    fn head_raw_paths_present(&self) -> Result<BTreeSet<Vec<u8>>> {
        let Some(head) = self.head_opt()? else {
            return Ok(BTreeSet::new());
        };
        let out = self
            .git
            .exec_bytes(&["ls-tree", "-r", "--name-only", "-z", &head], &[], None)?;
        if out.code != 0 {
            return err("git", format!("git ls-tree 失败：{}", out.stderr.trim()));
        }
        Ok(parse_nul_paths(&out.stdout).into_iter().collect())
    }

    /// Filter out UTF-8 paths already tracked in `HEAD` (in-process via git
    /// library when available), keeping all non-UTF-8 paths for a lazy check.
    pub(in crate::workdir) fn exclude_utf8_in_head(
        &self,
        paths: &[Vec<u8>],
    ) -> Result<Vec<Vec<u8>>> {
        let utf8: Vec<&str> = paths
            .iter()
            .filter_map(|p| std::str::from_utf8(p).ok())
            .collect();
        let in_head = if utf8.is_empty() {
            BTreeSet::new()
        } else {
            self.head_paths_present(&utf8)?
        };
        Ok(paths
            .iter()
            .filter(|p| !std::str::from_utf8(p).is_ok_and(|s| in_head.contains(s)))
            .cloned()
            .collect())
    }

    /// Lazily exclude any non-UTF-8 paths that are tracked in `HEAD`.
    fn exclude_non_utf8_in_head(&self, mut paths: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>> {
        if paths.iter().any(|p| std::str::from_utf8(p).is_err()) {
            let head_raw = self.head_raw_paths_present()?;
            paths.retain(|p| !head_raw.contains(p));
        }
        Ok(paths)
    }

    /// Run `git check-ignore` with NUL-delimited raw paths (`--no-index` skips
    /// `.git/index`), preserving git's output order. Prepends `./` so literal
    /// names starting with `:` (such as `:ign` or `:(glob)foo`) are never
    /// parsed as pathspec magic.
    pub(in crate::workdir) fn check_ignore_raw(
        &self,
        paths: &[Vec<u8>],
        no_index: bool,
    ) -> Result<Vec<Vec<u8>>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for p in paths {
            input.extend_from_slice(b"./");
            input.extend_from_slice(p);
            input.push(0);
        }
        let args: &[&str] = if no_index {
            &["check-ignore", "--no-index", "-z", "--stdin"]
        } else {
            &["check-ignore", "-z", "--stdin"]
        };
        let out = self.git.exec_bytes(args, &[], Some(&input))?;
        if out.code == 1 {
            return Ok(Vec::new());
        }
        if out.code != 0 {
            return err(
                "git",
                format!("git check-ignore 失败：{}", out.stderr.trim()),
            );
        }
        Ok(parse_nul_paths(&out.stdout)
            .into_iter()
            .map(|p| p.strip_prefix(b"./").unwrap_or(&p).to_vec())
            .collect())
    }

    pub(super) fn check_ignore_set(
        &self,
        paths: &[Vec<u8>],
        no_index: bool,
    ) -> Result<HashSet<Vec<u8>>> {
        Ok(self
            .check_ignore_raw(paths, no_index)?
            .into_iter()
            .collect())
    }

    /// Reject `--path` arguments that point directly to an entire git-ignored
    /// directory instead of silently falling back to a full scan (W14 #2).
    pub(super) fn reject_ignored_dirs(&self, specs: &[(Vec<u8>, PathBuf)]) -> Result<()> {
        let dir_specs: Vec<Vec<u8>> = specs
            .iter()
            .filter(|(bytes, rel)| {
                !is_root_spec(bytes)
                    && fs::symlink_metadata(self.root.join(rel))
                        .is_ok_and(|m| m.file_type().is_dir())
            })
            .map(|(bytes, _)| bytes.clone())
            .collect();
        if dir_specs.is_empty() {
            return Ok(());
        }
        let ignored = check_wt_on_err(self, self.check_ignore_raw(&dir_specs, false))?;
        if let Some(first) = ignored.first() {
            let shown = String::from_utf8_lossy(first);
            return err("path", format!("路径指向被 git 忽略的目录：{shown}"));
        }
        Ok(())
    }

    /// Return the subset of `paths` that match git ignore rules and are NOT
    /// tracked in `HEAD` or force-added to the user's real `.git/index`.
    pub(super) fn filter_effectively_ignored(&self, paths: &[Vec<u8>]) -> Result<HashSet<Vec<u8>>> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let check_candidates = self.exclude_utf8_in_head(paths)?;
        if check_candidates.is_empty() {
            return Ok(HashSet::new());
        }
        // Fast `--no-index` pass never reads `.git/index` for ordinary non-ignored files.
        let matched = self.check_ignore_raw(&check_candidates, true)?;
        if matched.is_empty() {
            return Ok(HashSet::new());
        }
        // Second pass against the real index automatically excludes `git add -f` paths.
        let ignored = self.check_ignore_raw(&matched, false)?;
        let ignored = self.exclude_non_utf8_in_head(ignored)?;
        Ok(ignored.into_iter().collect())
    }

    /// Whether `HEAD` or the real `.git/index` tracks any entry under directory `dir_bytes`.
    pub(super) fn tracked_under_dir(
        &self,
        editor: &mut TreeEditor<'_>,
        head_tree: Option<&str>,
        dir_bytes: &[u8],
    ) -> Result<bool> {
        if let Some(ht) = head_tree
            && editor.lookup(ht, dir_bytes)?.is_some()
        {
            return Ok(true);
        }
        let out = if let Ok(s) = std::str::from_utf8(dir_bytes) {
            self.git.exec_bytes(
                &["--literal-pathspecs", "ls-files", "-z", "--cached", "--", s],
                &[],
                None,
            )?
        } else {
            self.git
                .exec_bytes(&["ls-files", "-z", "--cached"], &[], None)?
        };
        if out.code != 0 {
            return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
        }
        Ok(out
            .stdout
            .split(|&b| b == 0)
            .any(|p| path_is_or_under(p, dir_bytes)))
    }

    pub(in crate::workdir) fn cached_ignored(
        &self,
        env: &[(&str, &str)],
        scope: Option<&[Vec<u8>]>,
    ) -> Result<Vec<Vec<u8>>> {
        if matches!(scope, Some([])) {
            return Ok(Vec::new());
        }
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ];
        let utf8_scope: Option<Vec<&str>> = scope.and_then(|dirs| {
            if dirs.iter().any(|d| is_root_spec(d)) {
                return Some(vec![]);
            }
            let strs: Vec<&str> = dirs
                .iter()
                .map(|d| std::str::from_utf8(d).ok())
                .collect::<Option<_>>()?;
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
        let mut paths = parse_nul_paths(&out.stdout);
        if let Some(dirs) = filter {
            // A large index delta can exceed the argument limit. Look up
            // literal paths and their ancestors without a quadratic scan.
            let selected: HashSet<&[u8]> = dirs.iter().map(Vec::as_slice).collect();
            paths.retain(|p| {
                selected.contains(p.as_slice())
                    || p.iter()
                        .enumerate()
                        .any(|(i, &b)| b == b'/' && selected.contains(&p[..i]))
            });
        }
        Ok(paths)
    }

    /// Prune newly ignored cached entries for scoped paths (both directories
    /// and single files, W14 #1). Non-directory UTF-8 files that are tracked in
    /// `HEAD` cannot be dropped and are filtered out in-process so tracked
    /// single-file snapshots start zero extra git subprocesses.
    pub(super) fn drop_newly_ignored_scoped(&self, index: &str, specs: &[Vec<u8>]) -> Result<()> {
        if specs.iter().any(|s| is_root_spec(s) || is_rule_path(s)) {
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

    /// Drop paths from the private index that now match ignore rules, unless
    /// still tracked in `HEAD` or the user's real index (`git add -f`).
    pub(super) fn drop_newly_ignored(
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
            }) => (tmp_ignored, Some(real_ignored)),
            None => (self.cached_ignored(&env, scope)?, None),
        };
        if ignored.is_empty() {
            return Ok(());
        }
        let candidates = self.exclude_utf8_in_head(&ignored)?;
        if candidates.is_empty() {
            return Ok(());
        }
        let in_real: BTreeSet<Vec<u8>> = match cached_real {
            Some(set) => set,
            None => self.cached_ignored(&[], scope)?.into_iter().collect(),
        };
        let remaining: Vec<Vec<u8>> = candidates
            .into_iter()
            .filter(|p| !in_real.contains(p))
            .collect();
        if remaining.is_empty() {
            return Ok(());
        }
        let to_remove = self.exclude_non_utf8_in_head(remaining)?;
        if to_remove.is_empty() {
            return Ok(());
        }
        let input = pack_nul_paths(to_remove.iter().map(Vec::as_slice));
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
