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
        step.touched = paths.is_none() || !step.writes.is_empty();
        return step;
    };
    let look = Look::from(&out);
    step.before = before(state, &look);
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
    if look.change.is_none() || state.change != look.change {
        return None;
    }
    let next = match look.published {
        Some(_) => look.version_seq == state.version_seq + 1,
        None => look.version == state.version,
    };
    next.then(|| state.version.clone()).flatten()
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
    let old = state.version_base.as_deref().or(state.base.as_deref());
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

/// The agent made a commit in this step and left nothing uncommitted. HEAD
/// moving because aigit brought main in does not count.
pub fn committed(state: &DirState, place: &Place, look: &Look, head: Option<&str>) -> bool {
    let (Some(old), Some(new)) = (state.head.as_deref(), head) else {
        return false;
    };
    if old == new {
        return false;
    }
    let brought = look.caught_up_from.is_some() && look.base != state.base;
    !brought && clean(place)
}

/// The directory works on another change now (the old one landed or was
/// closed): what was written for the old one is not waiting any more.
pub fn switch(state: &mut DirState, look: &Look) {
    if look.change != state.change {
        state.batch.clear();
        state.idle_steps = 0;
        state.change = look.change.clone();
    }
}

/// Remember what the directory looks like after this step.
pub fn observe(state: &mut DirState, look: &Look, head: Option<String>) {
    switch(state, look);
    state.version = look.version.clone();
    state.version_seq = look.version_seq;
    state.version_tree = look.version_tree.clone();
    state.version_base = look.version_base.clone();
    if look.version.is_some() {
        state.recorded = look.version.clone();
    }
    state.base = look.base.clone();
    if head.is_some() {
        state.head = head;
    }
}
