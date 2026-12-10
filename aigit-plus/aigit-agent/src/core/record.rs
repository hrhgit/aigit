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
    let main = snap.main.as_deref().or(state.repo.main.as_deref());
    if let Some(subject) = own_commit_subject(place, new, &exclude, snap.base.as_deref(), main) {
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
            "--format=%P%x1f%(trailers:key=Aigit-Catch-Up,valueonly,separator=%x2c)",
            new,
        ])
        .ok()?;
    let (parents, trailer) = out.trim_end_matches(['\n', '\r']).split_once('\x1f')?;
    if parents.split_whitespace().count() < 2 {
        return None;
    }
    if is_catch_up_merge(parents, trailer) && snap.caught_up_from.is_some() {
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
    let main = snap.main.as_deref().or(state.repo.main.as_deref());
    let landed_head = snap.last_landed.as_ref().and_then(|ll| ll.head.as_deref());
    if head == base || main == Some(head) || landed_head == Some(head) {
        return None;
    }
    // If a previous change landed and closed via a catch-up merge commit
    // `[old_commit, main]`, the new change has `last_landed == None` while
    // `HEAD`'s tree already equals `base`'s tree; do not reuse that old title.
    if same_tree(place, head, base) {
        return None;
    }
    let mut stop = vec![base];
    if let Some(m) = main
        && !m.is_empty()
        && m != base
    {
        stop.push(m);
    }
    if let Some(lh) = landed_head
        && !lh.is_empty()
        && !stop.contains(&lh)
    {
        stop.push(lh);
    }
    own_commit_subject(place, head, &stop, Some(base), main).filter(|s| !s.trim().is_empty())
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

fn tree_equals(place: &Place, commit: &str, tree: &str) -> bool {
    let expr = format!("{commit}^{{tree}}");
    place
        .git(&["rev-parse", &expr])
        .ok()
        .is_some_and(|out| out.trim() == tree)
}

fn is_ancestor(place: &Place, anc: &str, desc: &str) -> bool {
    anc == desc
        || place
            .git_code(&["merge-base", "--is-ancestor", anc, desc])
            .is_ok_and(|(code, _)| code == 0)
}

/// Find the subject of the newest non-merge commit reachable from `new` that
/// is not reachable from `exclude`, `base`, or a clean `Aigit-Catch-Up` merge
/// boundary along `new`'s first-parent chain.
///
/// Clean `Aigit-Catch-Up` truncation follows the same criterion as
/// `crates/aigit/src/workdir/land.rs::clean_catch_up_stop` and
/// `crates/aigit/src/workdir/report.rs::commits_under_catch_up`.
pub fn own_commit_subject(
    place: &Place,
    new: &str,
    exclude: &[&str],
    base: Option<&str>,
    main: Option<&str>,
) -> Option<String> {
    let mut stops: Vec<&str> = exclude.iter().copied().filter(|s| !s.is_empty()).collect();
    if let Some(b) = base.filter(|s| !s.is_empty())
        && !stops.contains(&b)
    {
        stops.push(b);
    }
    let (sha, subject) = newest_non_merge(place, new, &stops)?;
    if sha == new {
        return Some(subject);
    }
    let Some(catch_up_stop) = clean_catch_up_stop(place, new, &stops, base, main) else {
        return Some(subject);
    };
    stops.push(&catch_up_stop);
    newest_non_merge(place, new, &stops).map(|(_, s)| s)
}

fn newest_non_merge(place: &Place, new: &str, stops: &[&str]) -> Option<(String, String)> {
    let mut args = vec!["log", "--no-merges", "-n", "1", "--format=%H%x1f%s", new];
    if !stops.is_empty() {
        args.push("--not");
        args.extend_from_slice(stops);
    }
    let out = place.git(&args).ok()?;
    let line = out.trim_end_matches(['\n', '\r']);
    if line.is_empty() {
        return None;
    }
    let (sha, subject) = line.split_once('\x1f')?;
    Some((sha.to_string(), subject.to_string()))
}

/// First clean `Aigit-Catch-Up` merge along `head`'s first-parent chain whose
/// tree already matched its `main` parent (`p2`), stopping before `stops` /
/// `main`. Mirrors `crates/aigit/src/workdir/land.rs::clean_catch_up_stop` and
/// `crates/aigit/src/workdir/report.rs::commits_under_catch_up`.
fn clean_catch_up_stop(
    place: &Place,
    head: &str,
    stops: &[&str],
    base: Option<&str>,
    main: Option<&str>,
) -> Option<String> {
    let mut args = vec![
        "log",
        "--first-parent",
        "--format=%H%x1f%T%x1f%P%x1f%(trailers:key=Aigit-Catch-Up,valueonly,separator=%x2c)%x00",
        head,
    ];
    let extra_main = main.filter(|m| !m.is_empty() && !stops.contains(m));
    if !stops.is_empty() || extra_main.is_some() {
        args.push("--not");
        args.extend_from_slice(stops);
        if let Some(m) = extra_main {
            args.push(m);
        }
    }
    let out = place.git(&args).ok()?;
    for entry in out.split('\0') {
        let entry = entry.trim_start_matches(['\n', '\r']);
        if entry.is_empty() {
            continue;
        }
        let mut parts = entry.splitn(4, '\x1f');
        let (Some(sha), Some(tree), Some(parents), Some(trailer)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Some(p2) = catch_up_main_parent(parents, trailer) else {
            continue;
        };
        if !tree_equals(place, p2, tree) {
            continue;
        }
        let on_trunk = base.is_some_and(|b| is_ancestor(place, p2, b))
            || main.is_some_and(|m| Some(m) != base && is_ancestor(place, p2, m));
        if on_trunk || (base.is_none() && main.is_none()) {
            return Some(sha.to_string());
        }
    }
    None
}

/// If a commit is a catch-up merge created by aigit (`apply.rs`)—two parents
/// `[head, main]` and an `Aigit-Catch-Up: <main>` trailer matching `p2`—return
/// its second (`main`) parent SHA.
fn catch_up_main_parent<'a>(parents: &'a str, catch_up_trailer: &str) -> Option<&'a str> {
    let mut ps = parents.split_whitespace();
    let (Some(_p1), Some(p2), None) = (ps.next(), ps.next(), ps.next()) else {
        return None;
    };
    let trailer = catch_up_trailer.trim();
    (!trailer.is_empty() && trailer.split(',').map(str::trim).any(|v| v == p2)).then_some(p2)
}

/// Whether a commit is a catch-up merge created by aigit (`apply.rs`):
/// two parents `[head, main]` and an `Aigit-Catch-Up: <main>` trailer.
fn is_catch_up_merge(parents: &str, catch_up_trailer: &str) -> bool {
    catch_up_main_parent(parents, catch_up_trailer).is_some()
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
    fn catch_up_merge_matches_trailer() {
        assert!(is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "222222222222abcd\n"
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 333333333333abcd",
            "222222222222abcd"
        ));
        assert!(!is_catch_up_merge("1111111111111111 222222222222abcd", ""));
        assert!(!is_catch_up_merge("222222222222abcd", "222222222222abcd"));
    }
}
