//! Syncing force-tracked ignored paths from the user's real index (`<gitdir>/index`)
//! into the private snapshot index (`aigit-index`).
//!
//! Rule (add direction only): any path tracked in `<gitdir>/index`, matching
//! git ignore rules, missing from the private index, and currently present in
//! the worktree is brought into the private index via `git add -f`.
//!
//! Steady-state cost is zero extra git processes: we stamp `<gitdir>/index`
//! in O(1) (file identity, length, mtime, and trailing checksum bytes) and skip
//! querying `<gitdir>/index` whenever its stamp has not changed.
use super::WorkDir;
use aigit_core::error::{Result, err};
use aigit_core::platform;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

/// O(1) observation of `<gitdir>/index`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RealIndexStamp {
    /// `<gitdir>/index` does not exist yet.
    Missing,
    /// `<gitdir>/index` exists and was read consistently.
    Present(String),
    /// Transient or concurrent mutation prevented a consistent stamp; do not skip or cache.
    Uncertain,
}

/// Cached `ls-files --cached --ignored` results from `sync_real_ignored` so
/// `drop_newly_ignored` does not run duplicate git subprocesses in the same pass.
pub(super) struct IgnoredCache {
    pub tmp_ignored: Vec<Vec<u8>>,
    pub real_ignored: BTreeSet<Vec<u8>>,
}

/// Only paths present in exactly one index can require an edit when both
/// indexes use the worktree's ignore rules. A sparse or skip-worktree entry
/// could supply a different .gitignore, so require two plain indexes.
#[derive(Default)]
struct IgnoreCandidates {
    real_only: Vec<Vec<u8>>,
    tmp_only: Vec<Vec<u8>>,
}

type IgnoreDeltas = (Vec<Vec<u8>>, Vec<Vec<u8>>);

/// Outcome of `WorkDir::sync_real_ignored`.
pub(super) struct RealIndexSync {
    pub cache: Option<IgnoredCache>,
    /// `None`: leave `state.real_index_stamp` unchanged (skipped because steady).
    /// `Some(val)`: update `state.real_index_stamp = val` once `tmp.commit()` succeeds.
    pub next_stamp: Option<Option<String>>,
}

/// Stamp `<gitdir>/index` in O(1): OS file identity, byte length, nanosecond
/// mtime, and the trailing 32 bytes (which include git's SHA-1/SHA-256 index checksum).
pub(super) fn read_real_index_stamp(path: &Path) -> RealIndexStamp {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return RealIndexStamp::Missing,
        Err(_) => return RealIndexStamp::Uncertain,
    };
    let Some(stamp) = platform::file_stamp(path) else {
        return RealIndexStamp::Uncertain;
    };
    let Ok(meta) = file.metadata() else {
        return RealIndexStamp::Uncertain;
    };
    let len = meta.len();
    if len != stamp.len {
        return RealIndexStamp::Uncertain;
    }
    let tail_len = len.min(32) as usize;
    let mut tail = [0u8; 32];
    if tail_len > 0
        && (file.seek(SeekFrom::End(-(tail_len as i64))).is_err()
            || file.read_exact(&mut tail[..tail_len]).is_err())
    {
        return RealIndexStamp::Uncertain;
    }
    let mut hex = String::with_capacity(tail_len * 2);
    for b in &tail[..tail_len] {
        let _ = write!(&mut hex, "{b:02x}");
    }
    RealIndexStamp::Present(format!("{:?}:{len}:{}:{hex}", stamp.id, stamp.modified))
}

/// Whether `path` on disk is an addable worktree entry (regular file, symlink,
/// or embedded git repository — never a plain directory, which would make
/// `git add -f` recursively add untracked ignored files inside it).
fn worktree_path_addable(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let ft = meta.file_type();
    ft.is_file() || ft.is_symlink() || (ft.is_dir() && path.join(".git").symlink_metadata().is_ok())
}

impl WorkDir {
    fn ignore_candidates(&self, real_index: &Path, tmp_index: &str) -> Option<IgnoreCandidates> {
        if !self.git.has_library() {
            return None;
        }
        let real = self.git.plain_index(&fs::read(real_index).ok()?)?;
        let tmp = self.git.plain_index(&fs::read(tmp_index).ok()?)?;
        let mut candidates = IgnoreCandidates::default();
        let mut real_paths = real.paths().peekable();
        let mut tmp_paths = tmp.paths().peekable();
        while let (Some(&r), Some(&t)) = (real_paths.peek(), tmp_paths.peek()) {
            match r.cmp(t) {
                Ordering::Equal => {
                    real_paths.next();
                    tmp_paths.next();
                }
                Ordering::Less => {
                    candidates.real_only.push(r.to_vec());
                    real_paths.next();
                }
                Ordering::Greater => {
                    candidates.tmp_only.push(t.to_vec());
                    tmp_paths.next();
                }
            }
        }
        candidates.real_only.extend(real_paths.map(<[u8]>::to_vec));
        candidates.tmp_only.extend(tmp_paths.map(<[u8]>::to_vec));
        Some(candidates)
    }

    /// Bring force-tracked ignored paths from `<gitdir>/index` into `tmp_index`
    /// after `git add -A` when `<gitdir>/index` may have changed since the last
    /// full snapshot.
    pub(super) fn sync_real_ignored(
        &self,
        tmp_index: &str,
        had_private: bool,
    ) -> Result<RealIndexSync> {
        let real_index = self.gitdir.join("index");
        let stamp_before = read_real_index_stamp(&real_index);
        let candidates = match &stamp_before {
            RealIndexStamp::Missing => {
                return Ok(RealIndexSync {
                    cache: None,
                    next_stamp: Some(None),
                });
            }
            RealIndexStamp::Present(s)
                if had_private && self.state.real_index_stamp.as_deref() == Some(s.as_str()) =>
            {
                return Ok(RealIndexSync {
                    cache: None,
                    next_stamp: None,
                });
            }
            RealIndexStamp::Present(_) => self.ignore_candidates(&real_index, tmp_index),
            RealIndexStamp::Uncertain => None,
        };
        let mut classified = match candidates.as_ref() {
            Some(candidates) => Some(self.classify_ignored_deltas(candidates)?),
            None => None,
        };
        let stamp_after = read_real_index_stamp(&real_index);
        let stable_stamp = match (&stamp_before, &stamp_after) {
            (RealIndexStamp::Present(a), RealIndexStamp::Present(b)) if a == b => Some(a.clone()),
            _ => None,
        };
        if stable_stamp.is_none() && candidates.is_some() {
            // A concurrent git add may have introduced another force-tracked
            // path. Discard both scopes and leave the stamp uncached.
            classified = None;
        }

        let (real_ignored, tmp_ignored) = match classified {
            Some((real, tmp)) => (real, tmp),
            None => (
                self.cached_ignored(&[], None)?,
                self.cached_ignored(&[("GIT_INDEX_FILE", tmp_index)], None)?,
            ),
        };
        let real_set: BTreeSet<Vec<u8>> = real_ignored.into_iter().collect();
        let tmp_set: HashSet<&[u8]> = tmp_ignored.iter().map(Vec::as_slice).collect();
        let missing: Vec<&[u8]> = real_set
            .iter()
            .map(Vec::as_slice)
            .filter(|p| !tmp_set.contains(p))
            .collect();

        let mut any_missing_on_disk = false;
        if !missing.is_empty() {
            let (to_add, skipped) = self.filter_addable_real_paths(&missing)?;
            any_missing_on_disk = skipped;
            if !to_add.is_empty() {
                self.force_add_to_index(tmp_index, &to_add)?;
            }
        }

        // If any force-tracked ignored file in the real index is currently absent
        // from disk, leave the stamp uncached so recreating it later is picked up.
        let next_stamp = if any_missing_on_disk {
            None
        } else {
            stable_stamp
        };
        Ok(RealIndexSync {
            cache: Some(IgnoredCache {
                tmp_ignored,
                real_ignored: real_set,
            }),
            next_stamp: Some(next_stamp),
        })
    }

    /// Check only paths present in one plain index. Shared entries already
    /// agree, and HEAD entries in the private-only set cannot be removed.
    /// One `check-ignore --no-index` preserves the worktree's full Git rules
    /// while answering candidates from both index files.
    fn classify_ignored_deltas(&self, candidates: &IgnoreCandidates) -> Result<IgnoreDeltas> {
        let tmp_only = self.exclude_utf8_in_head(&candidates.tmp_only)?;
        let mut paths = Vec::with_capacity(candidates.real_only.len() + tmp_only.len());
        paths.extend(candidates.real_only.iter().cloned());
        paths.extend(tmp_only.iter().cloned());
        let ignored = self.check_ignore_raw(&paths, true)?;
        let real_paths: HashSet<&[u8]> = candidates.real_only.iter().map(Vec::as_slice).collect();
        let tmp_paths: HashSet<&[u8]> = tmp_only.iter().map(Vec::as_slice).collect();
        let mut real_ignored = Vec::new();
        let mut tmp_ignored = Vec::new();
        for path in ignored {
            if real_paths.contains(path.as_slice()) {
                real_ignored.push(path.clone());
            }
            if tmp_paths.contains(path.as_slice()) {
                tmp_ignored.push(path);
            }
        }
        Ok((real_ignored, tmp_ignored))
    }

    /// Filter raw git paths to those currently present as addable worktree
    /// entries. UTF-8 paths are checked in-process; non-UTF-8 paths (if any)
    /// use `git diff-files --diff-filter=D --name-only -z` against the real index.
    fn filter_addable_real_paths<'a>(&self, paths: &[&'a [u8]]) -> Result<(Vec<&'a [u8]>, bool)> {
        let deleted_raw = if paths.iter().any(|p| std::str::from_utf8(p).is_err()) {
            Some(self.real_index_deleted_raw()?)
        } else {
            None
        };
        let mut to_add = Vec::with_capacity(paths.len());
        let mut skipped = false;
        for &p in paths {
            let addable = match std::str::from_utf8(p) {
                Ok(s) => worktree_path_addable(&self.root.join(s)),
                Err(_) => !deleted_raw.as_ref().is_some_and(|d| d.contains(p)),
            };
            if addable {
                to_add.push(p);
            } else {
                skipped = true;
            }
        }
        Ok((to_add, skipped))
    }

    /// Raw paths tracked in `<gitdir>/index` that are missing from the worktree
    /// (or replaced by a plain directory).
    fn real_index_deleted_raw(&self) -> Result<HashSet<Vec<u8>>> {
        let out = self.git.exec_bytes(
            &["diff-files", "--diff-filter=D", "--name-only", "-z"],
            &[],
            None,
        )?;
        if out.code != 0 {
            return err("git", format!("git diff-files 失败：{}", out.stderr.trim()));
        }
        Ok(out
            .stdout
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    /// Add `paths` into `index` with `git add -f` via NUL-delimited stdin
    /// (handles large path counts, spaces, leading `:`, and non-UTF-8 bytes).
    fn force_add_to_index(&self, index: &str, paths: &[&[u8]]) -> Result<()> {
        let mut input = Vec::new();
        for p in paths {
            input.extend_from_slice(p);
            input.push(0);
        }
        let args = [
            "--literal-pathspecs",
            "add",
            "-f",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let env = [("GIT_INDEX_FILE", index)];
        let out = self.git.exec_input(&args, &env, Some(&input))?;
        if out.code != 0 {
            return err("git", format!("git add -f 失败：{}", out.stderr.trim()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "aigit-real-index-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn real_index_stamp_detects_missing_and_same_length_tail_change() {
        let dir = scratch_dir("stamp");
        let idx = dir.join("index");
        assert_eq!(read_real_index_stamp(&idx), RealIndexStamp::Missing);

        fs::write(&idx, b"DIRC000000000000000000000000000000000001").unwrap();
        let s1 = read_real_index_stamp(&idx);
        let s1_again = read_real_index_stamp(&idx);
        assert!(matches!(s1, RealIndexStamp::Present(_)));
        assert_eq!(s1, s1_again);

        // Even with identical length and same path/inode (in-place overwrite), tail bytes differ.
        fs::write(&idx, b"DIRC000000000000000000000000000000000002").unwrap();
        let s2 = read_real_index_stamp(&idx);
        assert!(matches!(s2, RealIndexStamp::Present(_)));
        assert_ne!(s1, s2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_path_addable_rejects_plain_dir_and_missing() {
        let dir = scratch_dir("addable");
        let file = dir.join("a.txt");
        let plain_dir = dir.join("sub");
        let nested_repo = dir.join("submod");
        fs::write(&file, b"ok").unwrap();
        fs::create_dir_all(&plain_dir).unwrap();
        fs::create_dir_all(nested_repo.join(".git")).unwrap();

        assert!(worktree_path_addable(&file));
        assert!(!worktree_path_addable(&plain_dir));
        assert!(worktree_path_addable(&nested_repo));
        assert!(!worktree_path_addable(&dir.join("absent")));

        let _ = fs::remove_dir_all(&dir);
    }
}
