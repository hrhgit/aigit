//! Automatic blocks, step two: dependency-set calculation, cold-start &
//! graph-unknown fallbacks, auto cache-key inputs, and periodic clean rebuilds.

use crate::Result;
use crate::bisect::EvalCtx;
use crate::config::{Config, Mode, SelectScope, TestUnit, block_key};
use crate::engine::RunOpts;
use crate::git::Repo;
use crate::readset::Touched;
use crate::state::{BlockRecord, StateDb};
use crate::{glob, now};
use aigit_graph::Graph;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const META_REFRESHED_AT: &str = "read_set_refreshed_at";
pub const META_RUNS_SINCE_REFRESH: &str = "read_set_runs_since_refresh";

/// Per-commit dependency graph cache shared across unit selection, cache-key
/// calculation, and Step 1 coverage checks within a single test round.
pub struct GraphCache<'a> {
    repo: &'a Repo,
    anchor: Option<String>,
    graphs: HashMap<String, Graph>,
}

impl<'a> GraphCache<'a> {
    pub fn new(repo: &'a Repo) -> Self {
        Self {
            repo,
            anchor: None,
            graphs: HashMap::new(),
        }
    }

    /// Build or incrementally update the dependency graph for `commit`.
    pub fn get(&mut self, commit: &str) -> Result<&Graph> {
        if !self.graphs.contains_key(commit) {
            let graph_repo = aigit_graph::Repo::from_git((**self.repo).clone());
            let built = match self.anchor.as_deref().and_then(|c| self.graphs.get(c)) {
                Some(base) => base
                    .update(&graph_repo, commit)
                    .or_else(|_| Graph::build(&graph_repo, commit))?,
                None => {
                    let g = Graph::build(&graph_repo, commit)?;
                    self.anchor = Some(commit.to_string());
                    g
                }
            };
            self.graphs.insert(commit.to_string(), built);
        }
        Ok(&self.graphs[commit])
    }

    /// Files transitively reached from `seeds` within each seed's package on `commit`.
    pub fn reached_in_package(
        &mut self,
        commit: &str,
        seeds: &[String],
    ) -> Result<BTreeSet<String>> {
        if seeds.is_empty() {
            return Ok(BTreeSet::new());
        }
        let seed_refs: Vec<&str> = seeds.iter().map(String::as_str).collect();
        let graph = self.get(commit)?;
        Ok(graph
            .transitive_dependencies_in_package(&seed_refs)
            .into_iter()
            .collect())
    }
}

/// Precomputed automatic dependency information passed to `Config::select_with_auto`.
#[derive(Debug, Default)]
pub struct AutoSelection {
    /// True when any configured named block lacks a recorded passing read set.
    pub cold_start: bool,
    /// True when `graphCheck` is enabled and any changed file is marked `unknown`.
    pub has_unknown_change: bool,
    /// Per-block extra dependency paths (`reads.seen ∪ reads.missing ∪ graph deps`).
    pub extra_deps: BTreeMap<String, BTreeSet<String>>,
}

/// How `commit_round` should update the periodic clean-refresh metadata.
#[derive(Debug, Clone, Copy, Default)]
pub enum RefreshUpdate {
    #[default]
    None,
    Reset(i64),
    Increment(u64),
}

/// A recorded empty read set is still evidence. Only load the paths when
/// there is no timestamp, borrowing the bisect cache or reading the DB once.
pub(crate) fn block_is_cold<R: std::borrow::Borrow<Touched>>(
    block: Option<&BlockRecord>,
    load: impl FnOnce() -> Result<R>,
) -> Result<bool> {
    if block.is_some_and(|b| b.read_set_at.is_some()) {
        return Ok(false);
    }
    let reads = load()?;
    let reads = reads.borrow();
    Ok(reads.seen.is_empty() && reads.missing.is_empty())
}

/// True when any configured named block has never recorded a passing read set.
pub fn is_cold_start(
    db: &StateDb,
    config: &Config,
    existing: &BTreeMap<String, BlockRecord>,
) -> Result<bool> {
    for name in config.blocks.keys() {
        let key = block_key(name);
        if block_is_cold(existing.get(&key), || db.reads(&key))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// True when the configured cadence (days or incremental rounds) calls for a
/// clean-build full rerun to replace accumulated `read_sets`.
pub fn is_clean_refresh_due(db: &StateDb, config: &Config, at: i64) -> Result<bool> {
    if !config.auto_blocks || config.blocks.is_empty() || !config.read_set {
        return Ok(false);
    }
    let refreshed_at = db
        .get_meta(META_REFRESHED_AT)?
        .and_then(|v| v.parse::<i64>().ok());
    let runs_since = db
        .get_meta(META_RUNS_SINCE_REFRESH)?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let runs_due = config.read_set_refresh_runs > 0
        && runs_since.saturating_add(1) >= config.read_set_refresh_runs;
    let age_due = config.read_set_refresh_days > 0
        && refreshed_at.is_some_and(|t| {
            at.saturating_sub(t) >= i64::from(config.read_set_refresh_days) * 86400
        });
    Ok(runs_due || age_due)
}

/// Build automatic dependency sets and fallback flags for `Config::select_with_auto`.
pub fn build_selection(
    ctx: &mut EvalCtx<'_>,
    existing: &BTreeMap<String, BlockRecord>,
    before: Option<&str>,
    main: &str,
    changed: Option<&[String]>,
) -> Result<AutoSelection> {
    let cold_start = is_cold_start(ctx.db, ctx.config, existing)?;
    if cold_start {
        return Ok(AutoSelection {
            cold_start: true,
            ..AutoSelection::default()
        });
    }
    let Some(changed) = changed.filter(|c| !c.is_empty()) else {
        return Ok(AutoSelection::default());
    };
    if ctx.config.graph_check && has_unknown_changed(ctx, before, main, changed)? {
        return Ok(AutoSelection {
            has_unknown_change: true,
            ..AutoSelection::default()
        });
    }
    let blocks: Vec<(String, Vec<String>)> = ctx
        .config
        .blocks
        .iter()
        .map(|(name, b)| (name.clone(), b.paths.clone()))
        .collect();
    let commits: Vec<&str> = match before {
        Some(b) if b != main => vec![b, main],
        _ => vec![main],
    };
    let mut extra_deps = BTreeMap::new();
    for (name, paths) in blocks {
        let reads = ctx.block_reads(&block_key(&name))?.clone();
        let mut deps: BTreeSet<String> = reads.seen.iter().chain(&reads.missing).cloned().collect();
        if ctx.config.graph_check {
            for &commit in &commits {
                let seeds = block_graph_seeds(ctx, commit, &paths, &reads)?;
                deps.extend(ctx.reached_in_package(commit, &seeds)?);
            }
        }
        extra_deps.insert(name, deps);
    }
    Ok(AutoSelection {
        cold_start: false,
        has_unknown_change: false,
        extra_deps,
    })
}

/// Compute `extra_deps` (`reads.seen ∪ reads.missing ∪ graph deps`) for `unit`'s
/// auto cache key on `commit`.
pub fn cache_deps(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    commit: &str,
) -> Result<BTreeSet<String>> {
    let reads = ctx.block_reads(&unit.key)?.clone();
    let mut extra: BTreeSet<String> = reads.seen.iter().chain(&reads.missing).cloned().collect();
    if ctx.config.graph_check {
        let seeds = block_graph_seeds(ctx, commit, &unit.paths, &reads)?;
        extra.extend(ctx.reached_in_package(commit, &seeds)?);
    }
    Ok(extra)
}

/// Decide which units to run for `main_commit`, whether a periodic clean rebuild
/// is triggered, and whether auto-blocks is in cold start.
pub fn select_units(
    ctx: &mut EvalCtx<'_>,
    existing: &BTreeMap<String, BlockRecord>,
    last_tested: Option<&str>,
    main_commit: &str,
    opts: RunOpts,
) -> Result<(Vec<TestUnit>, bool, bool)> {
    let config = ctx.config;
    let is_new_commit = last_tested != Some(main_commit);
    let changed_buf: Vec<String>;
    let scope = match last_tested {
        None => SelectScope::Initial,
        _ if opts.fresh => SelectScope::Initial,
        Some(prev) if prev == main_commit => SelectScope::Changed(&[]),
        Some(prev) if ctx.repo.is_ancestor(prev, main_commit)? => {
            changed_buf = ctx.repo.changed_paths(prev, main_commit)?;
            SelectScope::Changed(&changed_buf)
        }
        Some(_) => SelectScope::Rewritten,
    };
    if !config.auto_blocks || config.blocks.is_empty() {
        return Ok((config.select(opts.force_all, scope), false, false));
    }
    let cold_start = is_cold_start(ctx.db, config, existing)?;
    let any_failing = existing
        .values()
        .any(|b| config.has_unit_key(&b.block_key) && b.state == "failing");
    let clean_refresh = !cold_start
        && !any_failing
        && !opts.force_all
        && !opts.fresh
        && config.mode == Mode::Part
        && is_new_commit
        && is_clean_refresh_due(ctx.db, config, now())?
        && ctx.has_readfs();
    if clean_refresh {
        return Ok((config.all_blocks(true), true, false));
    }
    let changed = match scope {
        SelectScope::Changed(paths) => Some(paths),
        SelectScope::Initial | SelectScope::Rewritten => None,
    };
    let selection = build_selection(ctx, existing, last_tested, main_commit, changed)?;
    let units = config.select_with_auto(opts.force_all, scope, Some(&selection));
    Ok((units, false, selection.cold_start))
}

/// Decide how to update periodic clean-refresh metadata after a round succeeds.
#[allow(clippy::too_many_arguments)]
pub fn plan_refresh_update(
    db: &StateDb,
    config: &Config,
    existing: &BTreeMap<String, BlockRecord>,
    upserts: &BTreeMap<String, BlockRecord>,
    recorded_keys: &BTreeSet<String>,
    clean_refresh: bool,
    manual_fresh: bool,
    cold_start: bool,
    is_new_commit: bool,
    readfs_ok: bool,
) -> Result<RefreshUpdate> {
    if !config.auto_blocks || config.blocks.is_empty() {
        return Ok(RefreshUpdate::None);
    }
    let all_ran_ok = config
        .blocks
        .keys()
        .all(|n| upserts.get(&block_key(n)).is_some_and(|b| b.state == "ok"));
    let all_have_reads = config.blocks.keys().all(|n| {
        let key = block_key(n);
        recorded_keys.contains(&key) || existing.get(&key).is_some_and(|b| b.read_set_at.is_some())
    });
    if (clean_refresh || manual_fresh) && all_ran_ok && readfs_ok {
        return Ok(RefreshUpdate::Reset(now()));
    }
    let has_stamp = db.get_meta(META_REFRESHED_AT)?.is_some();
    if (cold_start || !has_stamp) && all_have_reads {
        return Ok(RefreshUpdate::Reset(now()));
    }
    if is_new_commit && !cold_start {
        let prev = db
            .get_meta(META_RUNS_SINCE_REFRESH)?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        return Ok(RefreshUpdate::Increment(prev.saturating_add(1)));
    }
    Ok(RefreshUpdate::None)
}

fn has_unknown_changed(
    ctx: &mut EvalCtx<'_>,
    before: Option<&str>,
    main: &str,
    changed: &[String],
) -> Result<bool> {
    // Prime both graphs before borrowing so `before` updates incrementally from `main`.
    let _ = ctx.graph_of(main)?;
    if let Some(b) = before.filter(|b| *b != main) {
        let _ = ctx.graph_of(b)?;
    }
    let after_g = ctx.graph_of(main)?.clone();
    let before_g = match before.filter(|b| *b != main) {
        Some(b) => Some(ctx.graph_of(b)?.clone()),
        None => None,
    };
    for path in changed {
        if ctx.config.is_ignored_only(path) {
            continue;
        }
        let in_after = after_g.file(path);
        let in_before = before_g.as_ref().and_then(|g| g.file(path));
        if in_after.is_some_and(|f| f.is_unknown())
            || in_before.is_some_and(|f| f.is_unknown())
            || (in_after.is_none() && in_before.is_none())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn block_graph_seeds(
    ctx: &mut EvalCtx<'_>,
    commit: &str,
    paths: &[String],
    reads: &Touched,
) -> Result<Vec<String>> {
    let tree = ctx.tree_paths(commit)?;
    Ok(tree
        .into_iter()
        .filter(|p| {
            glob::matches_any(paths, p) || reads.seen.contains(p) || reads.missing.contains(p)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_empty_reads_and_missing_files_are_not_cold() {
        let block = BlockRecord {
            read_set_at: Some(0),
            ..Default::default()
        };
        assert!(
            !block_is_cold(Some(&block), || -> Result<Touched> {
                panic!("a timestamp alone proves the read set was recorded")
            })
            .unwrap()
        );
        let mut reads = Touched::default();
        assert!(block_is_cold(None, || Ok(&reads)).unwrap());
        reads.missing.insert("optional.rs".into());
        assert!(!block_is_cold(None, || Ok(&reads)).unwrap());
        reads.missing.clear();
        reads.seen.insert("lib.rs".into());
        assert!(!block_is_cold(Some(&BlockRecord::default()), || Ok(reads)).unwrap());
    }
}
