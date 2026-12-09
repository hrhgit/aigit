//! Resolving which work directory a hook call belongs to, separating
//! cross-directory visitor writes from session ownership, and warning when a
//! tool writes outside the session's worktree into the repository's
//! `aigit.main` checkout (S-01, S-05, M-24).

use super::hook::Call;
use super::place::{self, Place};
use super::words;
use crate::contract::{HookEvent, Moment, Tool};
use std::path::{Path, PathBuf};

/// The most write paths of one call looked at to find its work directory.
const MAX_LOCATED: usize = 8;

/// Resolved target of a hook call.
pub enum Target {
    /// Normal call belonging to the session's own work directory (or `cwd` absent).
    Local(Place),
    /// Explicit cross-directory write into another worktree (not `aigit.main`):
    /// record version and report direct write-related words without altering the
    /// target directory's session or readlog (S-01).
    Visitor(Place),
    /// The session's `cwd` is outside any aigit worktree, yet an explicit write
    /// targeted an aigit repository's `aigit.main` checkout: warn directly
    /// without creating a state file for the main checkout (S-05).
    OutsideMainWrite(String),
}

/// Resolve which work directory a call acts on.
///
/// Only explicit write paths (`Tool::writes` on `AfterTool`) route across
/// worktrees; read-only and search calls always stay on `event.cwd` (S-01, M-24).
/// Main-checkout detection uses canonical path equality (`same_dir`) and caches
/// the lookup in [`Place`] so nested worktrees (e.g. `.claude/worktrees/agent-*`)
/// are never confused with the main checkout (S-05, M-24).
pub fn resolve_target(event: &HookEvent, cwd: Option<PathBuf>) -> Option<Target> {
    let cwd_place = cwd.as_deref().and_then(Place::locate);
    let writes = matches!(event.moment, Moment::BeforeTool | Moment::AfterTool)
        .then(|| event.tool.as_ref().and_then(|t| t.writes.as_deref()))
        .flatten()
        .unwrap_or(&[]);
    let mut main_cache: Option<(PathBuf, Option<(PathBuf, String)>)> = None;
    let mut outside_main: Option<(PathBuf, String, Vec<String>)> = None;

    for path in writes.iter().take(MAX_LOCATED) {
        let abs = match (&cwd, path.is_absolute()) {
            (_, true) => path.clone(),
            (Some(cwd), false) => cwd.join(path),
            (None, false) => continue,
        };
        let Some(dir) = abs.ancestors().find(|d| d.is_dir()) else {
            continue;
        };
        let Some(mut place) = Place::locate(dir) else {
            continue;
        };
        if let Some(cp) = &cwd_place
            && place::same_dir(&place.root, &cp.root)
        {
            seed_if_same_repo(cp, &main_cache);
            return Some(Target::Local(cp.clone()));
        }
        let mc = cached_main_checkout(&place, &mut main_cache);
        if let Some((main_root, branch)) = mc
            && place::same_dir(&place.root, &main_root)
        {
            if cwd_place.is_none()
                && let Some(rel) = place::relative_to(&main_root, &abs)
            {
                let entry =
                    outside_main.get_or_insert_with(|| (main_root.clone(), branch, Vec::new()));
                entry.2.push(rel);
            }
            continue;
        }
        place.cwd = cwd.unwrap_or_else(|| dir.to_path_buf());
        return Some(Target::Visitor(place));
    }

    if let Some(cp) = cwd_place {
        seed_if_same_repo(&cp, &main_cache);
        return Some(Target::Local(cp));
    }
    if let Some((main_root, branch, mut hit)) = outside_main
        && !hit.is_empty()
    {
        hit.sort();
        hit.dedup();
        return Some(Target::OutsideMainWrite(words::wrote_main_checkout(
            &main_root.to_string_lossy(),
            &branch,
            &hit,
        )));
    }
    None
}

fn cached_main_checkout(
    place: &Place,
    cache: &mut Option<(PathBuf, Option<(PathBuf, String)>)>,
) -> Option<(PathBuf, String)> {
    if let Some((common, mc)) = cache
        && place::same_dir(&place.common, common)
    {
        place.seed_main_checkout(mc.clone());
        return mc.clone();
    }
    let mc = place.main_checkout();
    *cache = Some((place.common.clone(), mc.clone()));
    mc
}

fn seed_if_same_repo(target: &Place, cache: &Option<(PathBuf, Option<(PathBuf, String)>)>) {
    if let Some((common, mc)) = cache
        && place::same_dir(&target.common, common)
    {
        target.seed_main_checkout(mc.clone());
    }
}

/// Whether `abs` belongs directly to the worktree rooted at `root` (and NOT to
/// a nested worktree inside `root`, such as `.claude/worktrees/agent-<id>`).
fn belongs_to_worktree(abs: &Path, root: &Path) -> bool {
    if !place::is_within(abs, root) {
        return false;
    }
    abs.ancestors()
        .find(|d| d.is_dir())
        .and_then(Place::locate)
        .is_some_and(|p| place::same_dir(&p.root, root))
}

/// When a tool wrote to target(s) outside `call.place`'s worktree that land
/// directly inside the repository's `aigit.main` checkout, return a warning
/// message. Runs zero `git` commands when all write targets stay in `call.place`
/// (including subdirectory-to-sibling edits), and reuses `Place`'s cached
/// `main_checkout` lookup when already resolved (S-05, M-24).
pub fn main_checkout_warning(call: &Call, tool: &Tool) -> Option<String> {
    let writes = tool.writes.as_deref()?;
    let outside: Vec<PathBuf> = writes
        .iter()
        .map(|p| call.place.absolute(p))
        .filter(|abs| !belongs_to_worktree(abs, &call.place.root))
        .collect();
    if outside.is_empty() {
        return None;
    }
    let (main_root, branch) = call.place.main_checkout()?;
    if place::same_dir(&call.place.root, &main_root) {
        return None;
    }
    let mut hit: Vec<String> = outside
        .iter()
        .filter(|abs| belongs_to_worktree(abs, &main_root))
        .filter_map(|abs| place::relative_to(&main_root, abs))
        .collect();
    if hit.is_empty() {
        return None;
    }
    hit.sort();
    hit.dedup();
    Some(words::wrote_main_checkout(
        &main_root.to_string_lossy(),
        &branch,
        &hit,
    ))
}
