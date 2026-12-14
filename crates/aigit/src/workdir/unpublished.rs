//! Detecting unpublished commits in a work directory for `aigit status`.
//!
//! Computed strictly from git commit and tree objects already reachable from
//! `HEAD`, `base`, `main`, the open change's latest version, and this
//! directory's landing history — zero working-tree file scans and zero extra
//! `git` subprocesses under the built-in git library.
use super::{State, WorkDir, items};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::git::{CommitInfo, Git};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Unpublished commit summary relative to `base` (or the open change's latest
/// published version).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Unpublished {
    pub commits: usize,
    pub files: usize,
}

impl Unpublished {
    pub(super) fn to_json(self) -> Value {
        json!({
            "commits": self.commits,
            "files": self.files,
        })
    }
}

fn is_catch_up_merge(info: &CommitInfo) -> bool {
    info.parents.len() >= 2 && !info.trailers(aigit_core::trailers::CATCH_UP).is_empty()
}

/// True when `info` is a clean `Aigit-Catch-Up` merge whose tree matches its
/// second parent (on trunk) and that trunk parent is already in `base` or `main`.
fn is_clean_catch_up_boundary(git: &Git, info: &CommitInfo, base: &str, main: &str) -> bool {
    let Some(p2) = info.parents.get(1) else {
        return false;
    };
    git.tree_of(p2).ok().as_deref() == Some(info.tree.as_str())
        && (git.is_ancestor(p2, base).unwrap_or(false)
            || (main != base && git.is_ancestor(p2, main).unwrap_or(false)))
}

/// Heads of live (unreverted) landings recorded in this directory's history.
fn live_landed_heads_in_history(history: &[Value], status: &Value) -> HashSet<String> {
    let mut landed = HashSet::new();
    for item in history {
        for l in items(&item["landings"]) {
            if l["reverted"].is_null()
                && let Some(h) = l["head"].as_str().filter(|s| !s.is_empty())
            {
                landed.insert(h.to_string());
            }
        }
    }
    for l in items(&status["landed"]) {
        if l["reverted"].is_null()
            && let Some(h) = l["head"].as_str().filter(|s| !s.is_empty())
        {
            landed.insert(h.to_string());
        }
    }
    landed
}

/// Count paths that differ between two trees, tolerating non-UTF-8 file names
/// without failing `aigit status`.
fn count_changed_paths(git: &Git, a: &str, b: &str) -> Result<usize> {
    if a == b {
        return Ok(0);
    }
    match git.changed_paths(a, b) {
        Ok(paths) => Ok(paths.len()),
        Err(e) if e.code == "path" => {
            let out = git.exec_bytes(
                &["diff-tree", "-r", "--name-only", "-z", "--no-renames", a, b],
                &[],
                None,
            )?;
            if out.code != 0 {
                return Err(e);
            }
            Ok(out
                .stdout
                .split(|&b| b == 0)
                .filter(|p| !p.is_empty())
                .count())
        }
        Err(e) => Err(e),
    }
}

struct WalkResult {
    commits: usize,
    newest_own_tree: Option<String>,
    oldest_parent: Option<String>,
    crossed_catch_up_trunk: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn walk_unpublished(
    git: &Git,
    head_info: CommitInfo,
    base: &str,
    main: &str,
    published_head: Option<&str>,
    published_tree: Option<&str>,
    landed_heads: &HashSet<String>,
) -> Result<WalkResult> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut result = WalkResult {
        commits: 0,
        newest_own_tree: None,
        oldest_parent: None,
        crossed_catch_up_trunk: None,
    };
    let mut pending_catch_up_trunk: Option<String> = None;
    let mut cur = head_info.sha.clone();
    let mut first_step = Some(head_info);

    while seen.insert(cur.clone()) {
        if cur == base
            || cur == main
            || git.is_ancestor(&cur, base)?
            || (main != base && git.is_ancestor(&cur, main)?)
        {
            break;
        }
        if published_head.is_some_and(|ph| cur == ph || git.is_ancestor(&cur, ph).unwrap_or(false))
            || landed_heads.contains(&cur)
        {
            break;
        }
        let info = match first_step.take() {
            Some(i) => i,
            None => git.commit_info(&cur)?,
        };
        if published_tree == Some(info.tree.as_str()) {
            break;
        }
        if is_catch_up_merge(&info) {
            if is_clean_catch_up_boundary(git, &info, base, main) {
                break;
            }
            if result.newest_own_tree.is_some()
                && pending_catch_up_trunk.is_none()
                && let Some(p2) = info.parents.get(1)
            {
                pending_catch_up_trunk = Some(p2.clone());
            }
        } else {
            result.commits += 1;
            if result.newest_own_tree.is_none() {
                result.newest_own_tree = Some(info.tree.clone());
            }
            if result.crossed_catch_up_trunk.is_none() && pending_catch_up_trunk.is_some() {
                result.crossed_catch_up_trunk = pending_catch_up_trunk.clone();
            }
            result.oldest_parent = info.parents.first().cloned();
        }
        let Some(parent) = info.parents.first() else {
            break;
        };
        cur = parent.clone();
    }
    Ok(result)
}

/// Compute how many local commits (and changed files in those commits) sit on
/// `HEAD` relative to `base` and have not been published yet (or were committed
/// after the open change's latest published version).
pub(super) fn detect(
    center: &Center,
    state: &State,
    head: &str,
    base: &str,
    main: &str,
    status: &Value,
    history: &[Value],
) -> Result<Unpublished> {
    if head.is_empty() || base.is_empty() || head == base {
        return Ok(Unpublished::default());
    }
    let head_info = center.git.commit_info(head)?;
    let open = status.is_object() && status["change"]["state"] == "open";
    let (published_tree, published_head, published_base) = if open {
        (
            status["version"]["tree"].as_str().filter(|s| !s.is_empty()),
            status["version"]["head"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(state.last_head.as_deref()),
            status["version"]["base"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(state.last_base.as_deref()),
        )
    } else {
        (None, None, None)
    };
    if published_tree == Some(head_info.tree.as_str()) {
        return Ok(Unpublished::default());
    }
    let base_tree = center.git.tree_of(base)?;
    if head_info.tree == base_tree {
        return Ok(Unpublished::default());
    }

    let landed_heads = live_landed_heads_in_history(history, status);
    let walked = walk_unpublished(
        &center.git,
        head_info,
        base,
        main,
        published_head,
        published_tree,
        &landed_heads,
    )?;
    if walked.commits == 0 {
        return Ok(Unpublished::default());
    }
    let target_tree = walked.newest_own_tree.unwrap_or_default();
    let ref_tree = if let Some(trunk) = walked.crossed_catch_up_trunk.as_deref() {
        center.git.tree_of(trunk)?
    } else if open
        && let Some(pt) = published_tree
        && published_base == Some(base)
    {
        pt.to_string()
    } else if let Some(parent) = walked.oldest_parent.as_deref() {
        center.git.tree_of(parent)?
    } else {
        center.git.empty_tree()?
    };
    let files = count_changed_paths(&center.git, &ref_tree, &target_tree)?;
    if files == 0 {
        return Ok(Unpublished::default());
    }
    Ok(Unpublished {
        commits: walked.commits,
        files,
    })
}

/// Working-tree uncommitted change count for human-readable `aigit status`
/// when no open change and no unpublished commits exist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UncommittedHint {
    #[default]
    Skipped,
    Clean,
    Dirty(usize),
    Failed,
}

/// Paths in `changed_paths(from_tree, to_tree)` that have uncommitted local
/// edits or untracked files in `wd` (read-only `GIT_OPTIONAL_LOCKS=0`), used
/// only on the error path when `git read-tree -m -u` refuses a dirty main checkout.
pub(crate) fn dirty_overlap_paths(wd: &WorkDir, from_tree: &str, to_tree: &str) -> Vec<String> {
    let Ok(incoming) = wd.git.changed_paths(from_tree, to_tree) else {
        return Vec::new();
    };
    if incoming.is_empty() {
        return Vec::new();
    }
    let Ok(out) = wd.git.exec_bytes(
        &["status", "--porcelain=v1", "-z"],
        &[("GIT_OPTIONAL_LOCKS", "0")],
        None,
    ) else {
        return Vec::new();
    };
    if out.code != 0 {
        return Vec::new();
    }
    let mut dirty = HashSet::new();
    let mut fields = out.stdout.split(|&b| b == 0);
    while let Some(rec) = fields.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        if let Ok(path) = std::str::from_utf8(&rec[3..]) {
            dirty.insert(path.to_string());
        }
        if (matches!(rec[0], b'R' | b'C') || matches!(rec[1], b'R' | b'C'))
            && let Some(orig) = fields.next()
            && let Ok(path) = std::str::from_utf8(orig)
        {
            dirty.insert(path.to_string());
        }
    }
    incoming.into_iter().filter(|p| dirty.contains(p)).collect()
}

/// Count unique entries in `git status --porcelain=v1 -z` output, skipping the
/// extra NUL-terminated original path emitted for rename/copy records.
pub(crate) fn count_porcelain_z(stdout: &[u8]) -> usize {
    let mut count = 0usize;
    let mut fields = stdout.split(|&b| b == 0);
    while let Some(rec) = fields.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        count += 1;
        if matches!(rec[0], b'R' | b'C') || matches!(rec[1], b'R' | b'C') {
            let _ = fields.next();
        }
    }
    count
}

/// Check uncommitted working-tree modifications (modified, deleted, staged, or
/// untracked non-ignored entries) strictly read-only (`GIT_OPTIONAL_LOCKS=0`)
/// for human-readable `aigit status` when no open change or unpublished commit
/// exists. Never runs on `--json`.
pub fn uncommitted_hint(center: &Center, report: &Value) -> UncommittedHint {
    let Some(workdir) = report["workdir"].as_str().filter(|s| !s.is_empty()) else {
        return UncommittedHint::Skipped;
    };
    if !report["status"].is_null()
        || report["unpublished"]["commits"].as_u64().unwrap_or(0) > 0
        || report["unresolved"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        return UncommittedHint::Skipped;
    }
    let (root, gitdir) = match WorkDir::find(center, std::path::Path::new(workdir)) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("aigit: 没能检查工作区未提交修改：{}", e.message);
            return UncommittedHint::Failed;
        }
    };
    let git = center.git.for_worktree(&root, &gitdir);
    match git.exec_bytes(
        &["status", "--porcelain=v1", "-z"],
        &[("GIT_OPTIONAL_LOCKS", "0")],
        None,
    ) {
        Ok(out) if out.code == 0 => match count_porcelain_z(&out.stdout) {
            0 => UncommittedHint::Clean,
            n => UncommittedHint::Dirty(n),
        },
        Ok(out) => {
            eprintln!("aigit: 没能检查工作区未提交修改：{}", out.stderr.trim());
            UncommittedHint::Failed
        }
        Err(e) => {
            eprintln!("aigit: 没能检查工作区未提交修改：{}", e.message);
            UncommittedHint::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::count_porcelain_z;

    #[test]
    fn count_porcelain_z_counts_modified_untracked_and_renames_accurately() {
        assert_eq!(count_porcelain_z(b""), 0);
        assert_eq!(count_porcelain_z(b" M README.md\0"), 1);
        assert_eq!(
            count_porcelain_z(b" M a.txt\0?? b.txt\0A  c.txt\0 D d.txt\0"),
            4
        );
        // Rename/copy emits a second NUL-delimited original path that must not double-count.
        assert_eq!(
            count_porcelain_z(b"R  new.txt\0old.txt\0C  copy.txt\0src.txt\0 M other.txt\0"),
            3
        );
        // Non-UTF-8 path bytes are counted cleanly.
        assert_eq!(count_porcelain_z(b"?? bad\xff.bin\0"), 1);
    }
}
