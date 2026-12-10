//! Read-only reverted-landing status computation for `aigit status --json` and
//! `aigit dirs --status --json` (Req 2).
//!
//! Never writes to `.git/objects` or `aigit-work.json`; zero extra queries or
//! git calls when the directory has no active reverted landings.
use super::origin::{dir_id, open_for_dir_at};
use super::reverted::{ActiveRevert, active_reverts_of, has_crossed, sort_newest_by_ancestry};
use super::{WorkDir, ask, items};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::{ExistingEntry, TreeEditor, TreeMode};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Content status of a reverted landing's changes in the work directory now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RevertedContent {
    Unchanged,
    Modified,
    Removed,
}

impl RevertedContent {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Modified => "modified",
            Self::Removed => "removed",
        }
    }
}

/// Structured report item emitted in `"reverted": [...]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RevertedReport {
    pub landing: String,
    pub revert_commit: String,
    pub change: String,
    pub version: String,
    pub title: String,
    pub reason: String,
    pub files: Vec<String>,
    pub crossed: bool,
    pub content: RevertedContent,
}

impl RevertedReport {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "landing": self.landing,
            "revert_commit": self.revert_commit,
            "change": self.change,
            "version": self.version,
            "title": self.title,
            "reason": self.reason,
            "files": self.files,
            "crossed": self.crossed,
            "content": self.content.as_str(),
        })
    }
}

/// Collect reverted-landing reports for one workdir (used by `report.rs`).
/// Fast path: returns `Ok(vec![])` with 0 git calls when there are no reverted
/// open changes and `absorbed_reverts` is empty.
pub(super) fn collect_for_workdir(
    center: &Center,
    wd: &WorkDir,
    base: &str,
    main: &str,
) -> Result<Vec<Value>> {
    let Some(me) = dir_id(&wd.gitdir) else {
        return Ok(Vec::new());
    };
    let open = match center.cached_reverted_for_dir(&me, main) {
        Some(list) => list,
        None => open_for_dir_at(center, &me, Some(main))?.1,
    };
    collect_from_items(
        center,
        &wd.root,
        &open,
        &wd.state.absorbed_reverts,
        wd.state.change.as_deref(),
        base,
        main,
    )
}

/// Collect reverted-landing reports for one directory inside `aigit dirs --status`
/// reusing the already-fetched `open_all` list (0 extra kernel requests when
/// `absorbed_reverts` is empty).
pub(super) fn collect_for_dir_entry(
    center: &Center,
    wd_root: &Path,
    open_for_dir: &[Value],
    absorbed_reverts: &[String],
    bound_change: Option<&str>,
    base: &str,
    main: &str,
) -> Result<Vec<Value>> {
    collect_from_items(
        center,
        wd_root,
        open_for_dir,
        absorbed_reverts,
        bound_change,
        base,
        main,
    )
}

fn collect_from_items(
    center: &Center,
    wd_root: &Path,
    open_items: &[Value],
    absorbed_ids: &[String],
    bound_change: Option<&str>,
    base: &str,
    main: &str,
) -> Result<Vec<Value>> {
    let mut extra_live: Vec<String> = Vec::new();
    for item in open_items {
        if bound_change.is_none() || item["id"].as_str() == bound_change {
            for l in items(&item["landings"]) {
                if l["reverted"].is_null()
                    && let Some(mc) = l["main_commit"].as_str().filter(|s| !s.is_empty())
                {
                    extra_live.push(mc.to_string());
                }
            }
        }
    }

    let mut active: Vec<ActiveRevert> = Vec::new();
    let mut seen_changes: HashSet<String> = HashSet::new();
    for item in open_items {
        if let Some(id) = item["id"].as_str() {
            seen_changes.insert(id.to_string());
        }
        active.extend(active_reverts_of(center, item, &[])?);
    }

    // Also include closed absorbed reverted changes (only queried when non-empty).
    let missing_absorbed: Vec<&str> = absorbed_ids
        .iter()
        .map(String::as_str)
        .filter(|id| !seen_changes.contains(*id))
        .collect();
    if !missing_absorbed.is_empty() {
        let resp = ask(
            center,
            json!({"op": "changes", "ids": missing_absorbed, "with": ["landings"], "on_disk": true}),
        )?;
        for item in items(&resp["changes"]) {
            if item["ok"] == true {
                active.extend(active_reverts_of(center, item, &extra_live)?);
            }
        }
    }
    if active.is_empty() {
        return Ok(Vec::new());
    }

    let active = sort_newest_by_ancestry(center, active, |r| &r.landing);
    let main_tree = if main.is_empty() {
        None
    } else {
        center.git.tree_of(main).ok()
    };
    let mut editor = TreeEditor::new(&center.git);
    let mut reports = Vec::new();
    let mut seen_landings = HashSet::new();
    for rev in active {
        if !seen_landings.insert(rev.landing.clone()) {
            continue;
        }
        if let Some(report) = build_report(
            center,
            &mut editor,
            wd_root,
            &rev,
            base,
            main_tree.as_deref(),
        )? {
            reports.push(report.to_json());
        }
    }
    Ok(reports)
}

fn build_report(
    center: &Center,
    editor: &mut TreeEditor<'_>,
    wd_root: &Path,
    rev: &ActiveRevert,
    base: &str,
    main_tree: Option<&str>,
) -> Result<Option<RevertedReport>> {
    let Ok(land_info) = center.git.commit_info(&rev.landing) else {
        return Ok(None);
    };
    let before_tree = match land_info.parents.first() {
        Some(p) => center.git.tree_of(p)?,
        None => center.git.empty_tree()?,
    };
    let mut files = center.git.changed_paths(&before_tree, &land_info.tree)?;
    files.sort();
    let crossed = has_crossed(center, &rev.revert_commit, base)?;
    let content = classify_landing(
        center,
        editor,
        wd_root,
        &before_tree,
        &land_info.tree,
        main_tree,
        &files,
    )?;
    let reason = revert_reason(center, &rev.revert_commit);
    let title = if !rev.title.is_empty() {
        rev.title.clone()
    } else {
        land_info.subject().trim().to_string()
    };
    Ok(Some(RevertedReport {
        landing: rev.landing.clone(),
        revert_commit: rev.revert_commit.clone(),
        change: rev.change.clone(),
        version: rev.version.clone(),
        title,
        reason,
        files,
        crossed,
        content,
    }))
}

/// Extract human-readable revert reason from `revert_commit`'s commit message
/// (strips `Aigit-*` trailer lines and empty lines).
fn revert_reason(center: &Center, revert_commit: &str) -> String {
    let Ok(info) = center.git.commit_info(revert_commit) else {
        return String::new();
    };
    let kept: Vec<&str> = info
        .message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Aigit-"))
        .collect();
    kept.join("\n")
}

fn read_tree_blob(
    center: &Center,
    editor: &mut TreeEditor<'_>,
    tree: &str,
    path: &str,
) -> Result<Option<Vec<u8>>> {
    let Some(ExistingEntry::File { mode, oid }) = editor.lookup(tree, path.as_bytes())? else {
        return Ok(None);
    };
    if mode == TreeMode::Commit {
        return Ok(Some(oid.into_bytes()));
    }
    let out = center
        .git
        .exec_bytes(&["cat-file", "blob", &oid], &[], None)?;
    if out.code == 0 {
        Ok(Some(out.stdout))
    } else {
        Ok(None)
    }
}

fn read_worktree_entry(root: &Path, rel: &str) -> Option<Vec<u8>> {
    let path = root.join(rel);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() {
        return fs::read_link(&path)
            .ok()
            .map(|t| t.to_string_lossy().as_bytes().to_vec());
    }
    if meta.is_file() {
        return fs::read(&path).ok();
    }
    None
}

fn classify_landing(
    center: &Center,
    editor: &mut TreeEditor<'_>,
    wd_root: &Path,
    before_tree: &str,
    landing_tree: &str,
    main_tree: Option<&str>,
    files: &[String],
) -> Result<RevertedContent> {
    if files.is_empty() {
        return Ok(RevertedContent::Removed);
    }
    let mut all_unchanged = true;
    let mut all_removed = true;
    for path in files {
        let before = read_tree_blob(center, editor, before_tree, path)?;
        let landing = read_tree_blob(center, editor, landing_tree, path)?;
        let main = match main_tree {
            Some(mt) => read_tree_blob(center, editor, mt, path)?,
            None => None,
        };
        let cur = read_worktree_entry(wd_root, path);
        let state = classify_file_bytes(
            before.as_deref(),
            landing.as_deref(),
            cur.as_deref(),
            main.as_deref(),
        );
        if state != RevertedContent::Unchanged {
            all_unchanged = false;
        }
        if state != RevertedContent::Removed {
            all_removed = false;
        }
    }
    if all_unchanged {
        Ok(RevertedContent::Unchanged)
    } else if all_removed {
        Ok(RevertedContent::Removed)
    } else {
        Ok(RevertedContent::Modified)
    }
}

/// Classify a single file touched by a reverted landing:
/// - Added (`before == None, landing == Some`): matches `landing` -> Unchanged; absent or matches `main` -> Removed; else Modified.
/// - Deleted (`before == Some, landing == None`): absent -> Unchanged; matches `before` or `main` -> Removed; else Modified.
/// - Modified (`before == Some, landing == Some`): byte-identical to `landing` -> Unchanged; matches `before`/`main` -> Removed;
///   UTF-8 text -> line-level hunk check so unrelated edits on other lines keep `Unchanged` until the reverted hunk itself changes.
pub(crate) fn classify_file_bytes(
    before: Option<&[u8]>,
    landing: Option<&[u8]>,
    cur: Option<&[u8]>,
    main: Option<&[u8]>,
) -> RevertedContent {
    if cur == landing {
        return RevertedContent::Unchanged;
    }
    if cur == before || (main.is_some() && cur == main) {
        return RevertedContent::Removed;
    }
    let (Some(b), Some(l), Some(c)) = (before, landing, cur) else {
        return RevertedContent::Modified;
    };
    let (Ok(b_str), Ok(l_str), Ok(c_str)) = (
        std::str::from_utf8(b),
        std::str::from_utf8(l),
        std::str::from_utf8(c),
    ) else {
        return RevertedContent::Modified;
    };
    if b.contains(&0) || l.contains(&0) || c.contains(&0) {
        return RevertedContent::Modified;
    }
    classify_text_hunks(b_str, l_str, c_str)
}

#[derive(Debug, PartialEq, Eq)]
struct LineHunk<'a> {
    start: usize,
    end: usize,
    repl: &'a [&'a str],
}

fn split_lines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        Vec::new()
    } else {
        s.split_inclusive('\n').collect()
    }
}

/// Compute minimal edit hunks transforming `old` into `new` via prefix/suffix
/// trimmed LCS DP (returns `None` if trimmed middle exceeds DP budget).
fn diff_hunks<'a>(old: &[&'a str], new: &'a [&'a str]) -> Option<Vec<LineHunk<'a>>> {
    let mut p = 0;
    let min_len = old.len().min(new.len());
    while p < min_len && old[p] == new[p] {
        p += 1;
    }
    let mut s = 0;
    while s < (min_len - p) && old[old.len() - 1 - s] == new[new.len() - 1 - s] {
        s += 1;
    }
    let oa = &old[p..old.len() - s];
    let nb = &new[p..new.len() - s];
    if oa.is_empty() && nb.is_empty() {
        return Some(Vec::new());
    }
    if oa.len().saturating_mul(nb.len()) > 2_000_000 {
        return None;
    }
    let m = oa.len();
    let n = nb.len();
    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if oa[i] == nb[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m || j < n {
        if i < m && j < n && oa[i] == nb[j] {
            i += 1;
            j += 1;
            continue;
        }
        let (start_i, start_j) = (i, j);
        while i < m || j < n {
            if i < m && j < n && oa[i] == nb[j] {
                break;
            }
            if i < m && (j == n || dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        hunks.push(LineHunk {
            start: p + start_i,
            end: p + i,
            repl: &new[p + start_j..p + j],
        });
    }
    Some(hunks)
}

fn hunks_overlap(a: &LineHunk<'_>, b: &LineHunk<'_>) -> bool {
    if a.start == a.end && b.start == b.end {
        a.start == b.start
    } else if a.start == a.end {
        b.start <= a.start && a.start <= b.end
    } else if b.start == b.end {
        a.start <= b.start && b.start <= a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

fn classify_text_hunks(before: &str, landing: &str, cur: &str) -> RevertedContent {
    let b_lines = split_lines(before);
    let l_lines = split_lines(landing);
    let c_lines = split_lines(cur);
    let (Some(rev_hunks), Some(cur_hunks)) = (
        diff_hunks(&l_lines, &b_lines),
        diff_hunks(&l_lines, &c_lines),
    ) else {
        return RevertedContent::Modified;
    };
    if rev_hunks.is_empty() {
        return RevertedContent::Removed;
    }
    let mut all_unchanged = true;
    let mut all_removed = true;
    for rh in &rev_hunks {
        let overlapping: Vec<&LineHunk<'_>> = cur_hunks
            .iter()
            .filter(|ch| hunks_overlap(rh, ch))
            .collect();
        if overlapping.is_empty() {
            all_removed = false;
        } else if overlapping.len() == 1
            && overlapping[0].start == rh.start
            && overlapping[0].end == rh.end
            && overlapping[0].repl == rh.repl
        {
            all_unchanged = false;
        } else {
            return RevertedContent::Modified;
        }
    }
    if all_unchanged {
        RevertedContent::Unchanged
    } else if all_removed {
        RevertedContent::Removed
    } else {
        RevertedContent::Modified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_modified_file_distinguishes_other_line_same_line_and_removed() {
        let before = b"1\n2\n3\n4\n5\n";
        let landing = b"1\nL1\n3\n4\n5\n";
        // Exact match -> Unchanged
        assert_eq!(
            classify_file_bytes(Some(before), Some(landing), Some(landing), Some(before)),
            RevertedContent::Unchanged
        );
        // Other-line edit -> still Unchanged (Case 2异行 / Case 3A异行 / main edit)
        let other_line = b"1\nL1\n3\n4\nNEW5\n";
        assert_eq!(
            classify_file_bytes(Some(before), Some(landing), Some(other_line), Some(before)),
            RevertedContent::Unchanged
        );
        // Same-line edit -> Modified (Case 2同行)
        let same_line = b"1\nFIXED\n3\n4\n5\n";
        assert_eq!(
            classify_file_bytes(Some(before), Some(landing), Some(same_line), Some(before)),
            RevertedContent::Modified
        );
        // Reverted hunk restored to `before` while keeping other-line edit -> Removed!
        let removed_with_other = b"1\n2\n3\n4\nNEW5\n";
        assert_eq!(
            classify_file_bytes(
                Some(before),
                Some(landing),
                Some(removed_with_other),
                Some(before)
            ),
            RevertedContent::Removed
        );
    }

    #[test]
    fn classify_added_and_deleted_and_binary_files() {
        // Added file
        assert_eq!(
            classify_file_bytes(None, Some(b"hello\n"), Some(b"hello\n"), None),
            RevertedContent::Unchanged
        );
        assert_eq!(
            classify_file_bytes(None, Some(b"hello\n"), Some(b"edited\n"), None),
            RevertedContent::Modified
        );
        assert_eq!(
            classify_file_bytes(None, Some(b"hello\n"), None, None),
            RevertedContent::Removed
        );
        // Deleted file
        assert_eq!(
            classify_file_bytes(Some(b"old\n"), None, None, Some(b"old\n")),
            RevertedContent::Unchanged
        );
        assert_eq!(
            classify_file_bytes(Some(b"old\n"), None, Some(b"old\n"), Some(b"old\n")),
            RevertedContent::Removed
        );
        assert_eq!(
            classify_file_bytes(Some(b"old\n"), None, Some(b"other\n"), Some(b"old\n")),
            RevertedContent::Modified
        );
        // Binary file
        assert_eq!(
            classify_file_bytes(
                Some(b"\x00a"),
                Some(b"\x00b"),
                Some(b"\x00b"),
                Some(b"\x00a")
            ),
            RevertedContent::Unchanged
        );
        assert_eq!(
            classify_file_bytes(
                Some(b"\x00a"),
                Some(b"\x00b"),
                Some(b"\x00c"),
                Some(b"\x00a")
            ),
            RevertedContent::Modified
        );
        assert_eq!(
            classify_file_bytes(
                Some(b"\x00a"),
                Some(b"\x00b"),
                Some(b"\x00a"),
                Some(b"\x00a")
            ),
            RevertedContent::Removed
        );
    }
}
