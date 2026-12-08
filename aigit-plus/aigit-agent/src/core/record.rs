//! Recording versions: after every tool call, `publish --path` for the files
//! the host says were written, a full `publish` after shell-like or unknown
//! tools, nothing after tools known not to write.

use super::look::Look;
use super::place::Place;
use super::run::{Aigit, git};
use super::state::DirState;
use crate::contract::Tool;
use std::path::PathBuf;

/// What one tool call did, as far as landing is concerned.
#[derive(Debug, Default)]
pub struct Step {
    /// The directory after the call, when a version was recorded.
    pub look: Option<Look>,
    /// The version recorded before this call, when it is certainly the one
    /// right before (see `DirState::version_seq`).
    pub before: Option<String>,
    /// Files the host says the call wrote (relative to the work directory).
    pub writes: Vec<String>,
    /// Files the call changed, as far as can be told.
    pub files: Vec<String>,
    /// The call changed something, even if not which files.
    pub touched: bool,
}

/// Record the version after `tool` and work out what it changed.
pub fn after_tool(state: &DirState, place: &Place, aigit: &Aigit, tool: &Tool) -> Step {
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
    let look = Look::from(&out);
    step.before = before(state, &look);
    if tool.ok == Some(false) && paths.is_some() && look.published.is_none() {
        // A file-writing tool that failed without changing disk wrote nothing (S-10).
        step.writes.clear();
        step.look = Some(look);
        return step;
    }
    step.files = match paths {
        Some(_) => step.writes.clone(),
        None => changed(state, place, &look, step.before.as_deref()),
    };
    step.touched = !step.files.is_empty() || (paths.is_none() && look.published.is_some());
    step.look = Some(look);
    step
}

/// The version recorded before this step, when the state file certainly
/// knows it: the same change, and this step's version is the next one (or
/// nothing new was recorded and it is the same one).
fn before(state: &DirState, look: &Look) -> Option<String> {
    if look.change.is_none() || state.repo.change != look.change {
        return None;
    }
    let next = match look.published {
        Some(_) => look.version_seq == state.repo.version_seq + 1,
        None => look.version == state.repo.version,
    };
    next.then(|| state.repo.version.clone()).flatten()
}

/// Files a shell-like call changed: between the version before and the one
/// after, less what main brought in meanwhile. On the first version of a new
/// change (`before` is `None`, `version_seq == 1`), diff against the version's
/// own base so `step.files` is not dropped.
fn changed(state: &DirState, place: &Place, look: &Look, before: Option<&str>) -> Vec<String> {
    let Some(after) = look.version.as_deref() else {
        return Vec::new();
    };
    if look.published.is_none() {
        return Vec::new();
    }
    let Some(before) = before else {
        if look.version_seq != 1 {
            return Vec::new();
        }
        let Some(base) = look.version_base.as_deref().or(look.base.as_deref()) else {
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
    let new = look.version_base.as_deref().or(look.base.as_deref());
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
    let out = git(
        &place.root,
        &["diff", "--name-only", "--no-renames", "-z", a, b, "--"],
    )
    .unwrap_or_default();
    out.split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// HEAD of the work directory.
pub fn head(place: &Place) -> Option<String> {
    git(&place.root, &["rev-parse", "--verify", "-q", "HEAD"]).ok()
}

/// HEAD of the work directory as aigit saw it when it said `look`, just
/// now; git is asked when aigit did not say.
pub fn head_of(place: &Place, look: &Look) -> Option<String> {
    look.head.clone().or_else(|| head(place))
}

/// No modified, staged or untracked files (ignored ones do not count).
pub fn clean(place: &Place) -> bool {
    git(&place.root, &["status", "--porcelain"]).is_ok_and(|out| out.trim().is_empty())
}

/// The subject of the newest commit made by this directory since `state.head`
/// (ignoring commits from main and aigit's own catch-up merges), when HEAD
/// moved and nothing is left uncommitted.
pub fn committed_subject(
    state: &DirState,
    place: &Place,
    look: &Look,
    head: Option<&str>,
) -> Option<String> {
    let (Some(old), Some(new)) = (state.repo.head.as_deref(), head) else {
        return None;
    };
    if old == new {
        return None;
    }
    let subject = own_commit_subject(place, old, new, look.base.as_deref())?;
    clean(place).then_some(subject)
}

/// Find the subject of the newest commit reachable from `new` that is not
/// reachable from `old` or `base`, skipping aigit's catch-up merge commits.
fn own_commit_subject(place: &Place, old: &str, new: &str, base: Option<&str>) -> Option<String> {
    let mut args = vec!["log", "--format=%P%x1f%s", new, "--not", old];
    if let Some(base) = base {
        args.push(base);
    }
    let out = git(&place.root, &args).ok()?;
    for line in out.lines() {
        let Some((parents, subject)) = line.split_once('\x1f') else {
            continue;
        };
        if !is_catch_up_merge(parents, subject) {
            return Some(subject.to_string());
        }
    }
    None
}

/// Whether a commit is a catch-up merge created by aigit (`finalize`):
/// two parents `[head, main]` and subject `aigit: 并入主干 <main-prefix>`.
fn is_catch_up_merge(parents: &str, subject: &str) -> bool {
    let mut ps = parents.split_whitespace();
    let (Some(_p1), Some(p2), None) = (ps.next(), ps.next(), ps.next()) else {
        return false;
    };
    let Some(rest) = subject.strip_prefix("aigit: 并入主干 ") else {
        return false;
    };
    let rest = rest.trim();
    !rest.is_empty() && p2.starts_with(rest)
}

/// The directory works on another change now (the old one landed or was
/// closed): clear every field scoped to the previous change via `close_change`.
pub fn switch(state: &mut DirState, look: &Look) {
    if look.change != state.repo.change {
        if state.repo.change.is_some() {
            state.close_change();
        }
        state.repo.change = look.change.clone();
    }
}

/// Remember what the directory looks like after this step.
pub fn observe(state: &mut DirState, look: &Look, head: Option<String>) {
    switch(state, look);
    state.repo.version = look.version.clone();
    state.repo.version_seq = look.version_seq;
    state.repo.version_tree = look.version_tree.clone();
    state.repo.version_base = look.version_base.clone();
    if look.version.is_some() {
        state.repo.recorded = look.version.clone();
    }
    state.repo.base = look.base.clone();
    if head.is_some() {
        state.repo.head = head;
    }
}

#[cfg(test)]
mod tests {
    use super::is_catch_up_merge;

    #[test]
    fn catch_up_merge_matches_only_aigit_two_parent_merges() {
        assert!(is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "aigit: 并入主干 222222222222"
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 222222222222abcd",
            "Merge branch 'aigit/main' into aigit/a"
        ));
        assert!(!is_catch_up_merge(
            "222222222222abcd",
            "aigit: 并入主干 222222222222"
        ));
        assert!(!is_catch_up_merge(
            "1111111111111111 333333333333abcd",
            "aigit: 并入主干 222222222222"
        ));
    }
}
