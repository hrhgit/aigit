//! Single-pass work-directory resolution for hook calls: locates each unique
//! parent directory of `Tool::writes` once (no path count cap), determines
//! whether the call is `Local`, `Visitor`, or `OutsideMainWrite`, and collects
//! main-checkout write warnings across all affected repositories in the same pass.

use super::place::{self, Place};
use super::texts;
use crate::contract::{HookInput, Moment};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Resolved target of a hook call.
pub enum Target {
    /// Normal call belonging to the session's own workdir (`cwd`).
    Local(Place),
    /// Command in another workdir or explicit cross-directory write outside main:
    /// record version and report direct write-related notes without altering the
    /// target directory's session or looklog.
    Visitor(Place),
    /// The session's `cwd` is outside any aigit workdir, yet one or more
    /// explicit writes targeted an aigit repository's `aigit.main` checkout.
    OutsideMainWrite,
}

/// Complete single-pass resolution result for one hook call.
pub struct Resolved {
    pub target: Target,
    /// The session's workdir, when known, for delivering visitor replies.
    pub cwd_place: Option<Place>,
    /// Main-checkout write warnings across every affected repository.
    pub main_warnings: Vec<String>,
}

type MainCheckoutCache = Vec<(PathBuf, Option<(PathBuf, String)>)>;

struct MainHit {
    root: PathBuf,
    branch: String,
    files: Vec<String>,
}

/// A shell running elsewhere must not register its session in the target.
fn command_target(cwd: &Path, origin: &Path) -> Option<Resolved> {
    let target = Place::locate_at(cwd)?;
    let source = Place::locate_at(origin);
    let local = source
        .as_ref()
        .is_some_and(|place| place::same_dir(&place.root, &target.root));
    Some(Resolved {
        target: if local {
            Target::Local(target)
        } else {
            Target::Visitor(target)
        },
        cwd_place: source,
        main_warnings: Vec::new(),
    })
}

/// Resolve target worktree, origin `cwd` place, and all main-checkout write
/// warnings in a single pass over `tool.writes`, caching `Place::locate` per
/// parent directory and `main_checkout` per repository.
pub fn resolve(input: &HookInput, cwd: Option<PathBuf>) -> Option<Resolved> {
    let event = &input.event;
    if let Some(origin) = input
        .command_origin
        .as_deref()
        .filter(|path| path.is_absolute())
        && event
            .tool
            .as_ref()
            .is_some_and(|tool| tool.command.is_some() && tool.writes.is_none())
    {
        return command_target(cwd.as_deref()?, origin);
    }
    let cwd_place = cwd.as_deref().and_then(Place::locate);
    let writes = matches!(event.moment, Moment::BeforeTool | Moment::AfterTool)
        .then(|| event.tool.as_ref().and_then(|t| t.writes.as_deref()))
        .flatten()
        .unwrap_or(&[]);

    let mut dir_cache: HashMap<PathBuf, Option<Place>> = HashMap::new();
    if let Some(c) = &cwd {
        dir_cache.insert(c.clone(), cwd_place.clone());
    }
    let mut main_cache: MainCheckoutCache = Vec::new();
    let mut main_hits: Vec<MainHit> = Vec::new();
    let mut first_target: Option<Target> = None;

    for path in writes {
        let abs = match (&cwd, path.is_absolute()) {
            (_, true) => path.clone(),
            (Some(c), false) => c.join(path),
            (None, false) => continue,
        };
        let Some(dir) = abs.ancestors().find(|d| d.is_dir()) else {
            continue;
        };
        let located = locate_cached(dir, &mut dir_cache);
        let Some(mut place) = located else {
            continue;
        };
        if let Some(cp) = &cwd_place
            && place::same_dir(&place.root, &cp.root)
        {
            if first_target.is_none() {
                first_target = Some(Target::Local(cp.clone()));
            }
            continue;
        }
        if let Some((main_root, branch)) = cached_main_checkout(&place, &mut main_cache)
            && place::same_dir(&place.root, &main_root)
        {
            let cwd_is_same_main = cwd_place
                .as_ref()
                .is_some_and(|cp| place::same_dir(&cp.root, &main_root));
            if !cwd_is_same_main && let Some(rel) = place::relative_to(&main_root, &abs) {
                record_main_hit(&mut main_hits, main_root, branch, rel);
            }
            continue;
        }
        if first_target.is_none() {
            place.cwd = cwd.clone().unwrap_or_else(|| dir.to_path_buf());
            first_target = Some(Target::Visitor(place));
        }
    }

    let main_warnings: Vec<String> = main_hits
        .into_iter()
        .filter(|h| !h.files.is_empty())
        .map(|mut h| {
            h.files.sort();
            h.files.dedup();
            texts::wrote_main_checkout(&h.root.to_string_lossy(), &h.branch, &h.files)
        })
        .collect();

    let target = match first_target {
        Some(t) => t,
        None => match &cwd_place {
            Some(cp) => Target::Local(cp.clone()),
            None if !main_warnings.is_empty() => Target::OutsideMainWrite,
            None => return None,
        },
    };
    if let Target::Local(place) | Target::Visitor(place) = &target {
        seed_if_cached(place, &main_cache);
    }
    Some(Resolved {
        target,
        cwd_place,
        main_warnings,
    })
}

fn locate_cached(dir: &Path, cache: &mut HashMap<PathBuf, Option<Place>>) -> Option<Place> {
    if let Some(cached) = cache.get(dir) {
        return cached.clone();
    }
    let found = Place::locate_at(dir);
    cache.insert(dir.to_path_buf(), found.clone());
    found
}

fn cached_main_checkout(place: &Place, cache: &mut MainCheckoutCache) -> Option<(PathBuf, String)> {
    for (common, mc) in cache.iter() {
        if place::same_dir(&place.common, common) {
            place.seed_main_checkout(mc.clone());
            return mc.clone();
        }
    }
    let mc = place.main_checkout();
    cache.push((place.common.clone(), mc.clone()));
    mc
}

fn seed_if_cached(target: &Place, cache: &MainCheckoutCache) {
    for (common, mc) in cache {
        if place::same_dir(&target.common, common) {
            target.seed_main_checkout(mc.clone());
            return;
        }
    }
}

fn record_main_hit(hits: &mut Vec<MainHit>, root: PathBuf, branch: String, rel: String) {
    if let Some(existing) = hits.iter_mut().find(|h| place::same_dir(&h.root, &root)) {
        existing.files.push(rel);
    } else {
        hits.push(MainHit {
            root,
            branch,
            files: vec![rel],
        });
    }
}
