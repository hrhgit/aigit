//! Recording and rolling back real git index (`<gitdir>/index`) entries for
//! journaled worktree writes (`WriteStep`).
//!
//! Before modifying `<gitdir>/index`, callers record `(path, before, after)`
//! for every path the step will change. On rollback, only entries still equal
//! to `after` are restored to `before` (deletions first, then writes, in one
//! atomic `git update-index -z --index-info` transaction with `index.lock`
//! backoff retry).
use super::super::WorkDir;
use super::apply::IndexCopy;
use aigit_core::Git;
use aigit_core::error::{Error, Result, err};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One file-level git index/tree entry (`mode` + object SHA).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(in crate::workdir) struct IndexEntry {
    pub(in crate::workdir) mode: String,
    pub(in crate::workdir) oid: String,
}

/// Recorded real-index change for one path during a `WriteStep`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(super) struct IndexPathRecord {
    pub(super) path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) before: Option<IndexEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) after: Option<IndexEntry>,
}

/// Raw file-level diff entry from `git diff-tree -r --raw -z --no-renames` or
/// `git diff-index --cached --raw -z --no-renames`.
pub(in crate::workdir) struct RawDiffEntry {
    pub(in crate::workdir) path: Vec<u8>,
    pub(in crate::workdir) src: Option<IndexEntry>,
    pub(in crate::workdir) dst: Option<IndexEntry>,
    pub(in crate::workdir) unmerged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RealIndexState {
    Clean(IndexEntry),
    Protected,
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

fn invalid_index() -> Error {
    Error::new("git", "无法辨认 Git 返回的索引条目，已停止更新暂存区")
}

fn fields<const N: usize>(bytes: &[u8]) -> Result<[&str; N]> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid_index())?;
    let mut parts = text.split(' ');
    let values = std::array::from_fn(|_| parts.next().unwrap_or(""));
    if parts.next().is_some() || values.contains(&"") {
        return Err(invalid_index());
    }
    Ok(values)
}

/// Paths stay byte strings until we need a journal entry or a diagnostic.
fn parse_raw_diff(stdout: &[u8]) -> Result<Vec<RawDiffEntry>> {
    let mut out = Vec::new();
    let mut parts = stdout.split_inclusive(|&b| b == 0);
    while let Some(header) = parts.next() {
        let raw = header
            .strip_prefix(b":")
            .and_then(|h| h.strip_suffix(b"\0"))
            .ok_or_else(invalid_index)?;
        let [src_mode, dst_mode, src_oid, dst_oid, status] = fields(raw)?;
        let path = parts
            .next()
            .and_then(|p| p.strip_suffix(b"\0"))
            .ok_or_else(invalid_index)?;
        if path.is_empty() || !matches!(status, "M" | "A" | "D" | "T" | "U") {
            return Err(invalid_index());
        }
        out.push(RawDiffEntry {
            path: path.to_vec(),
            src: entry_if_present(src_mode, src_oid),
            dst: entry_if_present(dst_mode, dst_oid),
            unmerged: status == "U",
        });
    }
    Ok(out)
}

/// Decompose both rename endpoints and both sides of directory/file swaps.
pub(in crate::workdir) fn diff_tree_entries(
    git: &Git,
    from: &str,
    to: &str,
) -> Result<Vec<RawDiffEntry>> {
    if from == to {
        return Ok(Vec::new());
    }
    if let Some(changes) = git.tree_changes(from, to) {
        use crate::workdir::resolution::file_entry_as_index;
        return Ok(changes
            .iter()
            .map(|change| RawDiffEntry {
                path: change.path.clone(),
                src: file_entry_as_index(change.before.clone()),
                dst: file_entry_as_index(change.after.clone()),
                unmerged: false,
            })
            .collect());
    }
    let out = git.exec_bytes(
        &[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--ignore-submodules=none",
            from,
            to,
        ],
        &[],
        None,
    )?;
    if out.code != 0 {
        return err("git", format!("git diff-tree 失败：{}", out.stderr.trim()));
    }
    parse_raw_diff(&out.stdout)
}

pub(in crate::workdir) fn path_to_utf8(path: Vec<u8>) -> Result<String> {
    String::from_utf8(path).map_err(|_| {
        Error::new(
            "path",
            "aigit 暂存区恢复不支持不是 UTF-8 的文件名，改名后再试",
        )
    })
}

impl IndexCopy {
    /// `write-tree` can omit intent-to-add, and a tree has no representation
    /// for assume-unchanged, skip-worktree or conflict stages.
    pub(super) fn unexpected_entries(
        &self,
        wd: &WorkDir,
        records: &[IndexPathRecord],
    ) -> Result<Vec<String>> {
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let present = read_index(&wd.git, &self.env()?, records)?;
        Ok(records
            .iter()
            .filter(|r| !matches_entry(present.get(r.path.as_bytes()), r.before.as_ref()))
            .map(|r| r.path.clone())
            .collect())
    }

    pub(super) fn diff_index_against(&self, git: &Git, tree: &str) -> Result<Vec<RawDiffEntry>> {
        diff_cached_index(git, tree, &self.env()?)
    }
}

pub(in crate::workdir) fn diff_cached_index(
    git: &Git,
    tree: &str,
    env: &[(&str, &str)],
) -> Result<Vec<RawDiffEntry>> {
    let out = git.exec_bytes(
        &[
            "diff-index",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--ignore-submodules=none",
            tree,
        ],
        env,
        None,
    )?;
    if out.code != 0 {
        return err("git", format!("git diff-index 失败：{}", out.stderr.trim()));
    }
    parse_raw_diff(&out.stdout)
}

/// A file is a possible collision at any ancestor of `path`, or beneath
/// `path/`. Never confuse a sibling with a common byte prefix for a child.
pub(super) fn overlaps<V>(entries: &BTreeMap<Vec<u8>, V>, path: &[u8]) -> bool {
    if ancestors(path).any(|prefix| entries.contains_key(prefix)) {
        return true;
    }
    let mut child = path.to_vec();
    child.push(b'/');
    entries
        .range(child.clone()..)
        .next()
        .is_some_and(|(key, _)| key.starts_with(&child))
}

fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter_map(|(i, b)| (*b == b'/').then_some(&path[..i]))
}

/// Restrict ordinary checks to the touched paths. Recovery needs ancestors
/// and descendants too. For large plans avoid a path list on the command line.
fn read_index(
    git: &Git,
    env: &[(&str, &str)],
    paths: &[IndexPathRecord],
) -> Result<BTreeMap<Vec<u8>, RealIndexState>> {
    // These literal paths are already spelled exactly as in the Git tree.
    let mut args = vec![
        "-c",
        "core.precomposeUnicode=false",
        "--literal-pathspecs",
        "ls-files",
        "-v",
        "--stage",
        "-z",
        "--",
    ];
    if paths.iter().map(|r| r.path.len() + 3).sum::<usize>() < 12_000 {
        args.extend(paths.iter().map(|r| r.path.as_str()));
    }
    let out = git.exec_bytes(&args, env, None)?;
    if out.code != 0 {
        return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
    }
    let mut found = BTreeMap::new();
    let mut empty = Vec::new();
    for raw in out.stdout.split_inclusive(|&b| b == 0) {
        let rec = raw.strip_suffix(b"\0").ok_or_else(invalid_index)?;
        let tab = rec
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(invalid_index)?;
        let path = &rec[tab + 1..];
        let [tag, mode, oid, stage] = fields(&rec[..tab])?;
        if stage == "0"
            && matches!(
                oid,
                "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
                    | "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
            )
        {
            empty.push((path, oid.len()));
        }
        let entry = match stage {
            "0" if tag == "H" => RealIndexState::Clean(IndexEntry {
                mode: mode.into(),
                oid: oid.into(),
            }),
            "0" | "1" | "2" | "3" => RealIndexState::Protected,
            _ => return Err(invalid_index()),
        };
        if path.is_empty() || matches!(found.get(path), Some(RealIndexState::Clean(_))) {
            return Err(invalid_index());
        }
        found.insert(path.to_vec(), entry);
    }
    // Only empty blobs can be intent-to-add placeholders. Git reports them
    // as normal H entries in ls-files, but excludes them from this diff.
    if let Some((_, len)) = empty.first() {
        let empty_tree = if *len == 40 {
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        } else {
            "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
        };
        let visible = git.exec_bytes(
            &[
                "diff-index",
                "--cached",
                "--ita-invisible-in-index",
                "--no-renames",
                "--name-only",
                "-z",
                empty_tree,
            ],
            env,
            None,
        )?;
        if visible.code != 0 {
            return err(
                "git",
                format!("无法辨认意向添加条目：{}", visible.stderr.trim()),
            );
        }
        let paths: BTreeSet<_> = visible.stdout.split(|&b| b == 0).collect();
        for (path, _) in empty {
            if !paths.contains(path) {
                found.insert(path.to_vec(), RealIndexState::Protected);
            }
        }
    }
    Ok(found)
}

fn matches_entry(state: Option<&RealIndexState>, expected: Option<&IndexEntry>) -> bool {
    match (state, expected) {
        (None, None) => true,
        (Some(RealIndexState::Clean(cur)), Some(want)) => cur == want,
        _ => false,
    }
}

impl WorkDir {
    /// Same-HEAD abandon: the reset is the last durable action before closing.
    pub(super) fn index_entries_settled(&self, records: &[IndexPathRecord]) -> Result<bool> {
        if records.is_empty() {
            return Ok(true);
        }
        if self.index_install_pending()? {
            return Ok(false);
        }
        let present = read_index(&self.git, &[], records)?;
        Ok(records
            .iter()
            .all(|r| !matches_entry(present.get(r.path.as_bytes()), r.before.as_ref())))
    }

    /// Undo matching entries only. Plan deletions before checking for surviving
    /// parents/children, then install the edit against that exact snapshot.
    /// Returns `true` when `<gitdir>/index` was rewritten (and stat-refreshed).
    pub(super) fn rollback_index_entries(
        &self,
        records: &[IndexPathRecord],
        hash_len: usize,
    ) -> Result<bool> {
        if records.is_empty() || self.index_install_pending()? {
            return Ok(false);
        }
        self.ensure_worktree()?;
        let copy = IndexCopy::new(self)?;
        let mut present = read_index(&self.git, &copy.env()?, &[])?;
        let mut undo = Vec::new();
        for r in records {
            if !matches_entry(present.get(r.path.as_bytes()), r.after.as_ref()) {
                continue;
            }
            if r.before.is_none() {
                present.remove(r.path.as_bytes());
            }
            undo.push(IndexPathRecord {
                path: r.path.clone(),
                before: r.after.clone(),
                after: r.before.clone(),
            });
        }
        undo.retain(|r| r.after.is_none() || !overlaps(&present, r.path.as_bytes()));
        if undo.is_empty() {
            return Ok(false);
        }
        copy.rollback(self, &undo, hash_len)?;
        Ok(true)
    }
}
