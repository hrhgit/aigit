//! Recording and rolling back real git index (`<gitdir>/index`) entries for
//! journaled worktree writes (`WriteStep`).
//!
//! Before modifying `<gitdir>/index`, callers record `(path, before, after)`
//! for every path the step will change. On rollback, only entries still equal
//! to `after` are restored to `before` (deletions first, then writes, in one
//! atomic `git update-index -z --index-info` transaction with `index.lock`
//! backoff retry).
use super::WorkDir;
use super::apply::INDEX_LOCK_BACKOFF_MS;
use aigit_core::Git;
use aigit_core::error::{Result, err};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// One file-level git index/tree entry (`mode` + object SHA).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexEntry {
    pub mode: String,
    pub oid: String,
}

/// Recorded real-index change for one path during a `WriteStep`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexPathRecord {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<IndexEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<IndexEntry>,
}

/// Raw file-level diff entry from `git diff-tree -r --raw -z --no-renames` or
/// `git diff-index --cached --raw -z --no-renames`.
pub(crate) struct RawDiffEntry {
    pub path: Vec<u8>,
    pub src: Option<IndexEntry>,
    pub dst: Option<IndexEntry>,
    pub unmerged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RealIndexState {
    Clean(IndexEntry),
    Unmerged,
}

fn entry_if_present(mode: &str, oid: &str) -> Option<IndexEntry> {
    if mode == "000000" {
        None
    } else {
        Some(IndexEntry {
            mode: mode.to_string(),
            oid: oid.to_string(),
        })
    }
}

/// Parse NUL-delimited `--raw -z --no-renames` output into file-level entries.
pub(crate) fn parse_raw_diff(stdout: &[u8]) -> Vec<RawDiffEntry> {
    let mut out = Vec::new();
    let mut parts = stdout.split(|&b| b == 0);
    while let Some(header) = parts.next() {
        if header.is_empty() {
            continue;
        }
        let Some(path) = parts.next() else {
            break;
        };
        let Ok(text) = std::str::from_utf8(header) else {
            continue;
        };
        let Some(rest) = text.strip_prefix(':') else {
            continue;
        };
        let mut fields = rest.split(' ');
        let (Some(src_mode), Some(dst_mode), Some(src_oid), Some(dst_oid), Some(status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        out.push(RawDiffEntry {
            path: path.to_vec(),
            src: entry_if_present(src_mode, src_oid),
            dst: entry_if_present(dst_mode, dst_oid),
            unmerged: status == "U",
        });
    }
    out
}

/// File-level diff between two trees (`git diff-tree -r --raw -z --no-renames`).
/// Directory/file swaps expand into deleting the old files and adding the new
/// file (or vice versa).
pub(crate) fn diff_tree_entries(git: &Git, from: &str, to: &str) -> Result<Vec<RawDiffEntry>> {
    if from == to {
        return Ok(Vec::new());
    }
    let out = git.exec_bytes(
        &["diff-tree", "-r", "--raw", "-z", "--no-renames", from, to],
        &[],
        None,
    )?;
    if out.code != 0 {
        return err("git", format!("git diff-tree 失败：{}", out.stderr.trim()));
    }
    Ok(parse_raw_diff(&out.stdout))
}

fn path_to_utf8(path: Vec<u8>) -> Result<String> {
    String::from_utf8(path).map_err(|_| {
        aigit_core::error::Error::new(
            "path",
            "aigit 暂存区恢复不支持不是 UTF-8 的文件名，改名后再试",
        )
    })
}

fn parse_ls_files_stage(stdout: &[u8], out: &mut BTreeMap<String, RealIndexState>) {
    for rec in stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let (Ok(meta), Ok(path)) = (
            std::str::from_utf8(&rec[..tab]),
            std::str::from_utf8(&rec[tab + 1..]),
        ) else {
            continue;
        };
        let mut fields = meta.split(' ');
        let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if stage != "0" {
            out.insert(path.to_string(), RealIndexState::Unmerged);
        } else if !matches!(out.get(path), Some(RealIndexState::Unmerged)) {
            out.insert(
                path.to_string(),
                RealIndexState::Clean(IndexEntry {
                    mode: mode.to_string(),
                    oid: oid.to_string(),
                }),
            );
        }
    }
}

fn query_paths_with_prefixes(records: &[IndexPathRecord]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for r in records {
        set.insert(r.path.clone());
        for (idx, _) in r.path.match_indices('/') {
            set.insert(r.path[..idx].to_string());
        }
    }
    set.into_iter().collect()
}

fn matches_entry(state: Option<&RealIndexState>, expected: Option<&IndexEntry>) -> bool {
    match (state, expected) {
        (None, None) => true,
        (Some(RealIndexState::Clean(cur)), Some(want)) => cur == want,
        _ => false,
    }
}

fn collides_with_surviving(
    path: &str,
    present: &BTreeMap<String, RealIndexState>,
    removed: &BTreeSet<&str>,
) -> bool {
    // Collides if an ancestor prefix survives as a file in the index.
    if path.match_indices('/').any(|(i, _)| {
        let prefix = &path[..i];
        present.contains_key(prefix) && !removed.contains(prefix)
    }) {
        return true;
    }
    // Collides if any surviving child lives beneath `path/`.
    let dir_prefix = format!("{path}/");
    present
        .range(dir_prefix.clone()..)
        .take_while(|(k, _)| k.starts_with(&dir_prefix))
        .any(|(k, _)| !removed.contains(k.as_str()))
}

impl WorkDir {
    fn diff_index_against(&self, to_tree: &str) -> Result<Vec<RawDiffEntry>> {
        let out = self.git.exec_bytes(
            &[
                "diff-index",
                "--cached",
                "--raw",
                "-z",
                "--no-renames",
                to_tree,
            ],
            &[],
            None,
        )?;
        if out.code != 0 {
            return err("git", format!("git diff-index 失败：{}", out.stderr.trim()));
        }
        Ok(parse_raw_diff(&out.stdout))
    }

    /// Snapshot real-index entries for paths that moving `from_tree -> to_tree`
    /// (`merge_index` or `read-tree -m -u`) will actually modify.
    pub(crate) fn plan_index_move(
        &self,
        from_tree: &str,
        to_tree: &str,
    ) -> Result<Vec<IndexPathRecord>> {
        if from_tree == to_tree {
            return Ok(Vec::new());
        }
        let touched: BTreeSet<Vec<u8>> = diff_tree_entries(&self.git, from_tree, to_tree)?
            .into_iter()
            .map(|e| e.path)
            .collect();
        if touched.is_empty() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for entry in self.diff_index_against(to_tree)? {
            if entry.unmerged || !touched.contains(&entry.path) || entry.dst == entry.src {
                continue;
            }
            records.push(IndexPathRecord {
                path: path_to_utf8(entry.path)?,
                before: entry.dst,
                after: entry.src,
            });
        }
        Ok(records)
    }

    /// Snapshot every real-index entry that `reset_index(to_tree)` will modify.
    pub(crate) fn plan_index_reset(&self, to_tree: &str) -> Result<Vec<IndexPathRecord>> {
        let mut records = Vec::new();
        for entry in self.diff_index_against(to_tree)? {
            if entry.unmerged || entry.dst == entry.src {
                continue;
            }
            records.push(IndexPathRecord {
                path: path_to_utf8(entry.path)?,
                before: entry.dst,
                after: entry.src,
            });
        }
        Ok(records)
    }

    fn read_real_index_entries(
        &self,
        paths: &[String],
    ) -> Result<BTreeMap<String, RealIndexState>> {
        let mut found = BTreeMap::new();
        let mut i = 0;
        while i < paths.len() {
            // Stay well below Windows' 32 KiB argv limit.
            let mut bytes = 0usize;
            let start = i;
            while i < paths.len() && (i == start || bytes + paths[i].len() < 16_000) {
                bytes += paths[i].len() + 1;
                i += 1;
            }
            let mut args = vec!["--literal-pathspecs", "ls-files", "--stage", "-z", "--"];
            args.extend(paths[start..i].iter().map(String::as_str));
            let out = self.git.exec_bytes(&args, &[], None)?;
            if out.code != 0 {
                return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
            }
            parse_ls_files_stage(&out.stdout, &mut found);
        }
        Ok(found)
    }

    /// Whether every recorded real-index path has already moved away from its
    /// pre-write `before` state (used for same-HEAD `Action::Abandon` settlement).
    pub(crate) fn index_entries_settled(&self, records: &[IndexPathRecord]) -> Result<bool> {
        if records.is_empty() {
            return Ok(true);
        }
        let paths: Vec<String> = records.iter().map(|r| r.path.clone()).collect();
        let present = self.read_real_index_entries(&paths)?;
        Ok(records
            .iter()
            .all(|r| !matches_entry(present.get(&r.path), r.before.as_ref())))
    }

    /// Roll back only those recorded paths whose real-index entry still equals
    /// what the interrupted step wrote (`after`), leaving later user edits intact.
    /// Applies deletions before writes in one atomic `update-index --index-info`
    /// call so directory/file swaps succeed cleanly; retries on `index.lock`.
    pub(crate) fn rollback_index_entries(
        &self,
        records: &[IndexPathRecord],
        hash_len: usize,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        self.ensure_worktree()?;
        let query = query_paths_with_prefixes(records);
        let present = self.read_real_index_entries(&query)?;
        let mut to_remove: BTreeSet<&str> = BTreeSet::new();
        let mut to_set: Vec<(&str, &IndexEntry)> = Vec::new();
        for r in records {
            if !matches_entry(present.get(&r.path), r.after.as_ref()) {
                continue;
            }
            match &r.before {
                None => {
                    to_remove.insert(r.path.as_str());
                }
                Some(entry) => to_set.push((r.path.as_str(), entry)),
            }
        }
        let safe_sets: Vec<_> = to_set
            .into_iter()
            .filter(|(p, _)| !collides_with_surviving(p, &present, &to_remove))
            .collect();
        if to_remove.is_empty() && safe_sets.is_empty() {
            return Ok(());
        }
        let zero = "0".repeat(hash_len.max(40));
        let mut payload = Vec::new();
        for path in &to_remove {
            payload.extend_from_slice(format!("0 {zero}\t{path}\0").as_bytes());
        }
        for (path, entry) in &safe_sets {
            payload.extend_from_slice(format!("{} {}\t{path}\0", entry.mode, entry.oid).as_bytes());
        }
        self.apply_index_info(&payload)
    }

    fn apply_index_info(&self, payload: &[u8]) -> Result<()> {
        let lock = self.gitdir.join("index.lock");
        let mut tries = 0usize;
        loop {
            let out =
                self.git
                    .exec_input(&["update-index", "-z", "--index-info"], &[], Some(payload))?;
            if out.code == 0 {
                // Refresh stat cache for clean files; ignore exit code 1 (dirty worktree).
                let _ = self
                    .git
                    .exec(&["update-index", "-q", "--refresh"], &[], None);
                return Ok(());
            }
            if lock.exists() {
                if let Some(&ms) = INDEX_LOCK_BACKOFF_MS.get(tries) {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(ms));
                    continue;
                }
                return err("busy", "index.lock 被占用");
            }
            return err("busy", format!("恢复暂存区失败：{}", out.stderr.trim()));
        }
    }
}
