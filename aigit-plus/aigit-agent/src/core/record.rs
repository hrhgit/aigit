//! Recording versions: after every tool call, `publish --path` for the files
//! the host says were written, a full `publish` after shell-like or unknown
//! tools, nothing after tools known not to write.

use super::place::Place;
use super::snapshot::Snapshot;
use super::state::DirState;
use crate::contract::Tool;
use aigit_plugin_kit::center::Client;
use std::path::PathBuf;

/// What one tool call did, as far as landing is concerned.
#[derive(Debug, Default)]
pub struct Step {
    /// The directory snapshot after the call, when a version was recorded.
    pub snapshot: Option<Snapshot>,
    /// The version recorded before this call, when it is certainly the one
    /// right before (see `RepoTrack::version_seq`).
    pub before: Option<String>,
    /// Files the host says the call wrote (relative to the workdir).
    pub writes: Vec<String>,
    /// Files the call changed, as far as can be told.
    pub files: Vec<String>,
    /// The call changed something, even if not which files.
    pub touched: bool,
    /// `publish` recorded a new version solely because main caught up into the
    /// directory (base advanced while user files were unchanged).
    pub catch_up_only: bool,
}

/// Record the version after `tool` and work out what it changed.
pub fn after_tool(state: &DirState, place: &Place, aigit: &Client, tool: &Tool) -> Step {
    let mut step = Step::default();
    let paths: Option<Vec<PathBuf>> = tool.writes.as_ref().map(|writes| {
        writes
            .iter()
            .filter(|p| place.relative(p).is_some())
            .map(|p| place.absolute(p))
            .collect()
    });
    if let Some(paths) = &paths {
        step.writes = paths.iter().filter_map(|p| place.relative(p)).collect();
        if paths.is_empty() {
            return step;
        }
    }
    let Ok(out) = aigit.publish(paths.as_deref().unwrap_or(&[])) else {
        // In the middle of a git merge and the like: nothing recorded now.
        if tool.ok != Some(false) {
            step.touched = paths.is_none() || !step.writes.is_empty();
        }
        return step;
    };
    let snap = Snapshot::from(&out);
    step.before = before(state, &snap);
    let base_moved = {
        let old = state
            .repo
            .version_base
            .as_deref()
            .or(state.repo.base.as_deref());
        let new = snap.version_base.as_deref().or(snap.base.as_deref());
        matches!((old, new), (Some(o), Some(n)) if o != n)
    };
    if tool.ok == Some(false) && paths.is_some() {
        let catch_up_only = snap.published.is_some()
            && step.before.is_some()
            && base_moved
            && changed(state, place, &snap, step.before.as_deref()).is_empty();
        if snap.published.is_none() || catch_up_only {
            // A file-writing tool that failed without changing user files wrote nothing.
            step.writes.clear();
            step.catch_up_only = catch_up_only;
            step.snapshot = Some(snap);
            return step;
        }
    }
    step.files = match paths {
        Some(_) => step.writes.clone(),
        None => changed(state, place, &snap, step.before.as_deref()),
    };
    step.catch_up_only = paths.is_none()
        && snap.published.is_some()
        && step.before.is_some()
        && base_moved
        && step.files.is_empty();
    step.touched = !step.files.is_empty()
        || (paths.is_none() && snap.published.is_some() && !step.catch_up_only);
    step.snapshot = Some(snap);
    step
}

/// The version recorded before this step, when the state file certainly
/// knows it: the same change, and this step's version is the next one (or
/// nothing new was recorded and it is the same one).
fn before(state: &DirState, snap: &Snapshot) -> Option<String> {
    if snap.change.is_none() || state.repo.change != snap.change {
        return None;
    }
    let next = match snap.published {
        Some(_) => snap.version_seq == state.repo.version_seq + 1,
        None => snap.version == state.repo.version,
    };
    next.then(|| state.repo.version.clone()).flatten()
}

/// Files a shell-like call changed: between the version before and the one
/// after, less what main caught up meanwhile. On the first version of a new
/// change (`before` is `None`, `version_seq == 1`), diff against the version's
/// own base so `step.files` is not dropped.
fn changed(state: &DirState, place: &Place, snap: &Snapshot, before: Option<&str>) -> Vec<String> {
    let Some(after) = snap.version.as_deref() else {
        return Vec::new();
    };
    if snap.published.is_none() {
        return Vec::new();
    }
    let Some(before) = before else {
        if snap.version_seq != 1 {
            return Vec::new();
        }
        let Some(base) = snap.version_base.as_deref().or(snap.base.as_deref()) else {
            return Vec::new();
        };
        return diff(place, base, after);
    };
    let mut files = diff(place, before, after);
    // By the bases of the two versions (an older state file knows only the
    // directory's base then).
    let old = state
        .repo
        .version_base
        .as_deref()
        .or(state.repo.base.as_deref());
    let new = snap.version_base.as_deref().or(snap.base.as_deref());
    if let (Some(old), Some(new)) = (old, new)
        && old != new
    {
        let from_main = diff(place, old, new);
        files.retain(|f| !from_main.contains(f));
    }
    files
}

/// Paths that differ between two commits.
pub fn diff(place: &Place, a: &str, b: &str) -> Vec<String> {
    aigit_plugin_kit::git::diff_names_at(&place.repo_dirs(), a, b).unwrap_or_default()
}

/// HEAD of the workdir.
pub fn head(place: &Place) -> Option<String> {
    place
        .head_fast()
        .or_else(|| place.git(&["rev-parse", "--verify", "-q", "HEAD"]).ok())
}

/// HEAD of the workdir as aigit saw it when it returned `snap`, just now.
pub fn head_of(place: &Place, snap: &Snapshot) -> Option<String> {
    snap.head.clone().or_else(|| compat_head_from_git(place))
}

/// 兼容过渡：第十轮之前的旧版 `aigit` 在 `status`/`publish` 回答里未带 `head`（或为 `null`），
/// 此时退回读当前工作目录的 `HEAD`。
/// 删除条件：确认所有已部署的 `aigit` 均返回 `head` 字段后，删掉此回退并直接用 `snap.head`。
fn compat_head_from_git(place: &Place) -> Option<String> {
    head(place)
}

/// The subject of the newest commit made by this directory since `prev_head`
/// (the HEAD recorded when this tool started or at the agent's previous
/// admitted hook), ignoring commits from main, merge commits, and any commit
/// already handled (`handled_head`).
///
/// Also treats merge finalization as a commit boundary: when `HEAD` moved to a
/// new merge commit (excluding pure background catch-ups where `Aigit-Catch-Up`
/// and `snap.caught_up_from` are both present) that carries unlanded own
/// commits of this directory, returns those unlanded commits' title (never the
/// merge commit's own `"Merge ..."` or `"aigit: 并入主干 ..."` title).
pub fn committed_subject(
    state: &DirState,
    prev_head: Option<&str>,
    handled_head: Option<&str>,
    place: &Place,
    snap: &Snapshot,
    head: Option<&str>,
    may_have_committed: bool,
) -> Option<String> {
    let new = head?;
    let old = match prev_head {
        Some(old) => old,
        None if may_have_committed && snap.version.is_some() => snap.base.as_deref()?,
        None => return None,
    };
    if old == new || handled_head == Some(new) {
        return None;
    }
    let mut exclude = vec![old];
    if let Some(h) = handled_head
        && !h.is_empty()
        && h != old
    {
        exclude.push(h);
    }
    if let Some(subject) = own_commit_subject(place, new, &exclude, snap.base.as_deref()) {
        return Some(subject);
    }
    merge_finalize_subject(state, place, snap, new)
}

/// If `new` is a merge commit finalized by a tool call (not a pure background
/// automatic catch-up) and carries unlanded own commits of this directory,
/// return the newest unlanded own commit's subject.
fn merge_finalize_subject(
    state: &DirState,
    place: &Place,
    snap: &Snapshot,
    new: &str,
) -> Option<String> {
    let out = place
        .git(&[
            "log",
            "-1",
            "--format=%P%x1f%s%x1f%(trailers:key=Aigit-Catch-Up,valueonly,separator=%x2c)",
            new,
        ])
        .ok()?;
    let mut parts = out.trim_end_matches(['\n', '\r']).splitn(3, '\x1f');
    let (Some(parents), Some(subject), Some(trailer)) = (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if parents.split_whitespace().count() < 2 {
        return None;
    }
    if is_catch_up_merge(parents, subject, trailer) && snap.caught_up_from.is_some() {
        return None;
    }
    unlanded_branch_subject_at(state, place, snap, new)
}

/// Subject of the newest unlanded local commit made on this directory's branch
/// (between `base` / kernel `last_landed.head` and `HEAD`, skipping merge
/// commits), used by non-commit landing signals and merge finalization so
/// agent-written commit messages are preserved instead of falling back to
/// `dir：files` or merge commit titles.
/// Runs zero `git` commands when `HEAD == base` or `HEAD == last_landed.head`.
pub fn unlanded_branch_subject(state: &DirState, place: &Place, snap: &Snapshot) -> Option<String> {
    let head = snap.head.as_deref().or(state.repo.head.as_deref())?;
    unlanded_branch_subject_at(state, place, snap, head)
}

fn unlanded_branch_subject_at(
    state: &DirState,
    place: &Place,
    snap: &Snapshot,
    head: &str,
) -> Option<String> {
    let base = snap.base.as_deref().or(state.repo.base.as_deref())?;
    let landed_head = snap.last_landed.as_ref().and_then(|ll| ll.head.as_deref());
    if head == base || landed_head == Some(head) {
        return None;
    }
    // If a previous change landed and closed via a catch-up merge commit
    // `[old_commit, main]`, the new change has `last_landed == None` while
    // `HEAD`'s tree already equals `base`'s tree; do not reuse that old title.
    if same_tree(place, head, base) {
        return None;
    }
    let mut stop = vec![base];
    if let Some(lh) = landed_head
        && !lh.is_empty()
        && lh != base
    {
        stop.push(lh);
    }
    own_commit_subject(place, head, &stop, Some(base)).filter(|s| !s.trim().is_empty())
}

fn same_tree(place: &Place, a: &str, b: &str) -> bool {
    let ta = format!("{a}^{{tree}}");
    let tb = format!("{b}^{{tree}}");
    let Ok(out) = place.git(&["rev-parse", &ta, &tb]) else {
        return false;
    };
    let mut lines = out.lines();
    matches!((lines.next(), lines.next(), lines.next()), (Some(x), Some(y), None) if x == y)
}

/// Find the subject of the newest non-merge commit reachable from `new` that
/// is not reachable from `exclude` or `base`.
pub fn own_commit_subject(
    place: &Place,
    new: &str,
    exclude: &[&str],
    base: Option<&str>,
) -> Option<String> {
    let mut args = vec!["log", "--format=%P%x1f%s%x00", new, "--not"];
    args.extend_from_slice(exclude);
    if let Some(base) = base
        && !exclude.contains(&base)
    {
        args.push(base);
    }
    let out = place.git(&args).ok()?;
    for entry in out.split('\0') {
        let entry = entry.trim_start_matches(['\n', '\r']);
        if entry.is_empty() {
            continue;
        }
        let Some((parents, subject)) = entry.split_once('\x1f') else {
            continue;
        };
        if parents.split_whitespace().count() < 2 {
            return Some(subject.to_string());
        }
    }
    None
}

/// Whether a commit is a catch-up merge created by aigit (`apply.rs`):
/// two parents `[head, main]` and an `Aigit-Catch-Up: <main>` trailer
/// (with centralized legacy-title fallback for pre-trailer commits).
fn is_catch_up_merge(parents: &str, subject: &str, catch_up_trailer: &str) -> bool {
    let mut ps = parents.split_whitespace();
    let (Some(_p1), Some(p2), None) = (ps.next(), ps.next(), ps.next()) else {
        return false;
    };
    let trailer = catch_up_trailer.trim();
    if !trailer.is_empty() {
        return trailer.split(',').map(str::trim).any(|v| v == p2);
    }
    is_legacy_catch_up_merge_subject(p2, subject)
}

/// 兼容过渡：旧版 `aigit` 建并入主干合并提交时未带 `Aigit-Catch-Up` trailer，
/// 只写中文标题 `aigit: 并入主干 <main 前缀>`。
/// 删除条件：所有工作目录的未落地提交里不再有旧式并入提交后删掉此函数。
fn is_legacy_catch_up_merge_subject(second_parent: &str, subject: &str) -> bool {
    let Some(rest) = subject.strip_prefix("aigit: 并入主干 ") else {
        return false;
    };
    let rest = rest.trim();
    !rest.is_empty() && second_parent.starts_with(rest)
}

/// The directory works on another change now (the old one landed or was
/// closed): clear every field scoped to the previous change via `close_change`.
pub fn switch(state: &mut DirState, snap: &Snapshot) {
    if snap.change != state.repo.change {
        if state.repo.change.is_some() {
            state.close_change();
        }
        state.repo.change = snap.change.clone();
    }
}

/// Remember what the directory looks like after this step.
pub fn observe(state: &mut DirState, snap: &Snapshot, head: Option<String>) {
    switch(state, snap);
    state.repo.version = snap.version.clone();
    state.repo.version_seq = snap.version_seq;
    state.repo.version_tree = snap.version_tree.clone();
    state.repo.version_base = snap.version_base.clone();
    if snap.version.is_some() {
        state.repo.recorded = snap.version.clone();
    }
    state.repo.base = snap.base.clone();
    if head.is_some() {
        state.repo.head = head;
    }
}

#[cfg(test)]
mod tests {
    use super::is_catch_up_merge;

    #[test]
    fn catch_up_merge_matches_trailer_and_legacy_subject() {
        // Structured `Aigit-Catch-Up` trailer matches regardless of subject wording.
        assert!(is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "any custom subject",
            "222222222222abcd\n"
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 333333333333abcd",
            "aigit: 并入主干 333333333333",
            "222222222222abcd"
        ));
        // Centralized legacy title fallback when trailer is absent.
        assert!(is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "aigit: 并入主干 222222222222",
            ""
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "Merge branch 'aigit/main' into aigit/a",
            ""
        ));
        assert!(!is_catch_up_merge(
            "222222222222abcd",
            "aigit: 并入主干 222222222222",
            "222222222222abcd"
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 333333333333abcd",
            "aigit: 并入主干 222222222222",
            ""
        ));
    }
}
