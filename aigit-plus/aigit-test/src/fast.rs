//! Compile on a separate checkout while the slow worker is busy. A result is
//! usable only at the exact commit, definition and environment observed.
use crate::bisect::{
    BisectOpts, BisectResult, EvalCtx, ItemProbe, MAX_ITEMS_PER_ROUND, ProbeOutcome, bisect_item,
};
use crate::config::{Config, Mode, TestUnit};
use crate::git::{Repo, short_id, trailers};
use crate::hash::{push_field, sha256_hex};
use crate::item::{Item, extract_items};
use crate::runner::RunOutcome;
use crate::state::{StateDb, WorkerLock};
use crate::{Result, notify, worker};
use aigit_plugin_kit::diagnostics::{Check, Results, definition};
use aigit_plugin_kit::fsutil::write_private_atomic;
use std::fs;
use std::path::{Path, PathBuf};

mod environment;
mod review;
pub use review::review;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    #[serde(flatten)]
    results: Results,
    #[serde(default)]
    pub environment: String,
}

impl std::ops::Deref for Snapshot {
    type Target = Results;

    fn deref(&self) -> &Results {
        &self.results
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Observation {
    pub ok: bool,
    pub main: String,
    pub definition: String,
    pub environment: String,
    pub timed_out: bool,
    #[serde(default)]
    pub not_run: bool,
    #[serde(default)]
    pub built_targets: Vec<String>,
    #[serde(default)]
    pub output_tail: String,
    pub check: Check,
    #[serde(default)]
    pub system: Option<aigit_plugin_kit::diagnostics::build::System>,
}

impl Observation {
    pub(crate) fn into_run_outcome(self) -> RunOutcome {
        RunOutcome {
            attempt: None,
            system: self.system.map(Box::new),
            passed: self.check.passed,
            diagnostics: self.check.diagnostics,
            built_targets: self.built_targets,
            timed_out: self.timed_out,
            not_run: self.not_run,
            output_tail: self.output_tail,
            test_cases: None,
            report_error: None,
            duration_ms: 0,
            cpu_user_ms: None,
            cpu_sys_ms: None,
        }
    }
}

pub fn wake(repo: &Repo, config: &Config, refresh: bool) -> Result<()> {
    let dir = repo.state_dir.join("fast");
    if !dir.join("results.json").exists()
        && (config.fast_commands.is_empty() || config.mode == Mode::Off)
    {
        return Ok(());
    }
    if refresh && dir.join("results.json").exists() {
        let snapshot = snapshot(&dir)?;
        let previous = snapshot.results;
        if repo.main_commit()?.as_deref() == Some(&previous.main)
            && previous.definition == config.fingerprint
            && snapshot.environment == environment::fingerprint(config)
            && previous
                .checks
                .iter()
                .all(|c| c.notified || address(c).is_none())
        {
            return Ok(());
        }
    }
    // Event wakeups also queue behind historical queries. Skipping a busy
    // lock here can lose a landing if the holder only serves an old commit.
    if !refresh || !crate::state::is_worker_locked(&dir)? {
        worker::spawn_background(repo, &dir, "_fast")?;
    }
    Ok(())
}

fn configured(repo: &Repo, mut config: Config) -> Result<(Config, Vec<TestUnit>)> {
    config.dir = repo.state_dir.join("work");
    config.read_set = false;
    config.auto_blocks = false;
    config.report.clear();
    config.cmd = None;
    let mut blocks = std::collections::BTreeMap::new();
    if config.mode != Mode::Off {
        for (key, value) in &config.fast_commands {
            let cmd = value.trim().to_owned();
            if cmd.is_empty() {
                continue;
            }
            if let Some(name) = key.strip_prefix("block:") {
                let Some(mut block) = config.blocks.get(name).cloned() else {
                    return crate::err("config", format!("快速检查找不到测试块 {name}"));
                };
                block.cmd = cmd;
                block.report.clear();
                block.rerun = None;
                block.merge = None;
                blocks.insert(name.to_string(), block);
            } else {
                config.cmd = Some(cmd);
            }
        }
    }
    config.blocks = blocks;
    let units = config.units();
    Ok((config, units))
}

pub(crate) fn snapshot(dir: &Path) -> Result<Snapshot> {
    match fs::read(dir.join("results.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Snapshot::default()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn previous(dir: &Path) -> Result<Results> {
    Ok(snapshot(dir)?.results)
}

/// Wait for the same checkout as the background worker. Resolve the request
/// inside the lock, without promoting an old baseline to the latest snapshot.
pub fn lookup(repo: &Repo, commit: &str, block: &str) -> Result<Observation> {
    worker::fast_round(repo, |fast, db, config, main| {
        let (config, units) = configured(fast, config)?;
        let Some(unit) = units.iter().find(|unit| unit.key == block) else {
            return crate::err("fast_disabled", format!("没有启用快速检查 {block}"));
        };
        if !matches!(commit.len(), 40 | 64)
            || !commit.bytes().all(|b| b.is_ascii_hexdigit())
            || repo.commit(commit)?.as_deref() != Some(commit)
            || !repo.is_ancestor(commit, main)?
        {
            return crate::err("fast_commit", "请指定主干历史中的完整提交号");
        }
        let mut ctx = EvalCtx::new(fast, db, &config, commit);
        ctx.fast_environment = Some(environment::fingerprint(&config));
        observe(&mut ctx, unit, commit)
    })
}

/// Observe `block_key`'s configured fast compile command on `commit` (including
/// detached merge commits constructed during bisect), using the fast worker's
/// isolated checkout, lock, and per-commit observation cache.
pub(crate) fn observe_commit(
    repo: &Repo,
    block_key: &str,
    commit: &str,
) -> Result<Option<Observation>> {
    let outer_cfg = Config::load(repo)?;
    if outer_cfg.mode == Mode::Off || !outer_cfg.has_fast_command(block_key) {
        return Ok(None);
    }
    let dir = repo.state_dir.join("fast");
    fs::create_dir_all(&dir)?;
    let _lock = WorkerLock::acquire_blocking(&dir)?;
    let mut fast = repo.clone();
    fast.state_dir = dir;
    let db = StateDb::open(&fast.state_dir)?;
    worker::cleanup_stale_running(&db, &fast)?;
    let (fast_cfg, units) = configured(&fast, Config::load(&fast)?)?;
    let Some(unit) = units.into_iter().find(|u| u.key == block_key) else {
        db.clear_finished()?;
        return Ok(None);
    };
    let mut ctx = EvalCtx::new(&fast, &db, &fast_cfg, commit);
    ctx.fast_environment = Some(environment::fingerprint(&fast_cfg));
    let res = observe(&mut ctx, &unit, commit);
    db.clear_finished()?;
    res.map(Some)
}

fn observe(ctx: &mut EvalCtx<'_>, unit: &TestUnit, commit: &str) -> Result<Observation> {
    Ok(observe_cached(ctx, unit, commit)?.0)
}

fn observe_cached(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    commit: &str,
) -> Result<(Observation, bool)> {
    let key = ctx.cache_key(unit, commit)?;
    let dir = ctx.repo.state_dir.join("versions").join(commit);
    let path = dir.join(format!("{key}.json"));
    match fs::read(&path) {
        Ok(bytes) => return Ok((serde_json::from_slice(&bytes)?, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let outcome = ctx.eval(unit, commit, "compiling", false)?.outcome;
    let result = Observation {
        ok: true,
        main: commit.into(),
        definition: ctx.config.fingerprint.clone(),
        environment: ctx.fast_environment.clone().unwrap(),
        timed_out: outcome.timed_out,
        not_run: outcome.not_run,
        built_targets: outcome.built_targets,
        output_tail: outcome.output_tail,
        system: outcome.system.map(|system| *system),
        check: Check {
            block: unit.key.clone(),
            command: unit.cmd.clone(),
            passed: outcome.passed,
            diagnostics: outcome.diagnostics,
            ..Check::default()
        },
    };
    if !result.not_run && !result.timed_out {
        fs::create_dir_all(dir)?;
        write_private_atomic(&path, &serde_json::to_vec(&result)?, false, false)?;
    }
    Ok((result, false))
}

struct FastProbe<'a, 'b> {
    ctx: &'a mut EvalCtx<'b>,
    unit: &'a TestUnit,
}

impl ItemProbe for FastProbe<'_, '_> {
    fn repo(&self) -> &Repo {
        self.ctx.repo
    }

    fn eval(
        &mut self,
        item: &Item,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<ProbeOutcome> {
        let (outcome, cached) = if use_cache {
            let (obs, cached) = observe_cached(self.ctx, self.unit, commit)?;
            (obs.into_run_outcome(), cached)
        } else {
            let res = self.ctx.eval(self.unit, commit, phase, false)?;
            (res.outcome, false)
        };
        let verdict = item.judge(&outcome);
        Ok(ProbeOutcome {
            verdict,
            cached,
            outcome: Some(outcome),
        })
    }

    fn cache_id(&mut self, _item: &Item, commit: &str) -> Result<Option<String>> {
        Ok(Some(self.ctx.cache_key(self.unit, commit)?))
    }

    fn purge_cache(&mut self, item: &Item, commit: &str, cache_id: &str) {
        if !item.is_compile() {
            let path = self
                .ctx
                .repo
                .state_dir
                .join("versions")
                .join(commit)
                .join(format!("{cache_id}.json"));
            let _ = fs::remove_file(path);
        }
    }
}

fn item_origin_path(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    commit: &str,
    item_key: &str,
) -> Result<PathBuf> {
    let key = ctx.cache_key(unit, commit)?;
    let mut buf = Vec::new();
    push_field(&mut buf, &key);
    push_field(&mut buf, item_key);
    let digest = sha256_hex(&buf);
    Ok(ctx
        .repo
        .state_dir
        .join("origins")
        .join(format!("{digest}.json")))
}

fn load_origin(path: &Path) -> Result<Option<Option<String>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save_origin(path: &Path, culprit: Option<&str>) -> Result<()> {
    fs::create_dir_all(path.parent().expect("origin path has a directory"))?;
    write_private_atomic(path, &serde_json::to_vec(&culprit)?, false, false)?;
    Ok(())
}

pub fn run(repo: &Repo) -> Result<()> {
    worker::fast_round(repo, publish_latest)
}

fn publish_latest(repo: &Repo, db: &StateDb, config: Config, main: &str) -> Result<()> {
    let last = snapshot(&repo.state_dir)?;
    let old = last.results;
    let (config, units) = configured(repo, config)?;
    let mut ctx = EvalCtx::new(repo, db, &config, main);
    let environment = environment::fingerprint(&config);
    ctx.fast_environment = Some(environment.clone());
    let prior = (last.environment == environment).then_some(&old);
    let mut next = Snapshot {
        results: inspect(&mut ctx, &units, prior, main)?,
        environment,
    };
    if repo.main_commit()?.as_deref() != Some(main)
        || definition(&repo.common_dir)? != config.fingerprint
    {
        return Ok(());
    }
    let path = repo.state_dir.join("results.json");
    // Clear obsolete keys first. Persist new keys before sending, so a
    // restarted worker can retry or withdraw them even after a crash.
    for check in &old.checks {
        if let Some((dir, key)) = address(check)
            && !next
                .results
                .checks
                .iter()
                .any(|c| address(c) == address(check))
        {
            notify::clear_key(repo, dir, &key);
        }
    }
    if next.results.checks.is_empty() {
        if path.exists() {
            fs::remove_file(path)?;
        }
    } else {
        write_private_atomic(&path, &serde_json::to_vec(&next)?, false, false)?;
        if reconcile(repo, &config, &old, &mut next.results)? {
            write_private_atomic(&path, &serde_json::to_vec(&next)?, false, false)?;
        }
    }
    Ok(())
}

fn inspect(
    ctx: &mut EvalCtx<'_>,
    units: &[TestUnit],
    prior: Option<&Results>,
    main: &str,
) -> Result<Results> {
    let repo = ctx.repo;
    let fingerprint = ctx.config.fingerprint.as_str();
    let empty = Results::default();
    let old = prior.unwrap_or(&empty);
    let mut next = Results {
        main: main.into(),
        definition: fingerprint.into(),
        checks: Vec::new(),
    };
    if old.main == main && old.definition == fingerprint {
        return Ok(old.clone());
    }
    for check in &old.checks {
        if let Some((dir, key)) = address(check) {
            notify::mark_checking(repo, dir, &key);
        }
    }
    for unit in units {
        let before = old
            .checks
            .iter()
            .find(|c| old.definition == fingerprint && c.block == unit.key);
        let observation = observe(ctx, unit, main)?;
        if observation.not_run {
            if let Some(prev) = before {
                next.checks.push(prev.clone());
            }
            continue;
        }
        let outcome = observation.clone().into_run_outcome();
        let mut check = observation.check;
        if !check.passed && !observation.timed_out {
            let items = extract_items(&outcome);
            let old_is_ancestor = !old.main.is_empty() && repo.is_ancestor(&old.main, main)?;
            let mut found_culprit: Option<String> = None;
            for item in items.iter().take(MAX_ITEMS_PER_ROUND) {
                let mut item_culprit: Option<String> = None;
                if let Some(prev) = before.filter(|c| !c.passed)
                    && old_is_ancestor
                    && prev_contains_item(prev, item)
                {
                    let old_path = item_origin_path(ctx, unit, &old.main, &item.key())?;
                    if let Some(cached_origin) = load_origin(&old_path)? {
                        item_culprit = cached_origin;
                    } else if prev.culprit.is_some() {
                        item_culprit = prev.culprit.clone();
                    }
                }
                if item_culprit.is_none() {
                    let hint = before
                        .filter(|_| old_is_ancestor && old.main != main)
                        .map(|_| old.main.as_str());
                    let floor = before
                        .filter(|b| b.passed && old_is_ancestor && old.main != main)
                        .map(|_| old.main.as_str());
                    let mut probe = FastProbe { ctx, unit };
                    if let BisectResult::Culprit { commit, .. } = bisect_item(
                        &mut probe,
                        item,
                        main,
                        BisectOpts {
                            hint_good: hint,
                            hint_confirmed_good: floor.is_some(),
                            floor_good: floor,
                            require_baseline: false,
                            check_latest_main: true,
                            ..BisectOpts::default()
                        },
                    )? {
                        item_culprit = Some(commit);
                    }
                }
                if let Some(commit) = item_culprit {
                    // Keep per-item proof for callers on this baseline even if main advances.
                    let origin = item_origin_path(ctx, unit, main, &item.key())?;
                    save_origin(&origin, Some(&commit))?;
                    if found_culprit.is_none() {
                        found_culprit = Some(commit);
                    }
                }
            }
            check.culprit = found_culprit;
        }
        if let Some(commit) = &check.culprit
            && let Some(change) = trailers(&repo.commit_message(commit)?, "Aigit-Change").pop()
        {
            check.dir = notify::dir_of(repo, &change).ok();
        }
        next.checks.push(check);
    }
    Ok(next)
}

fn prev_contains_item(prev: &Check, item: &Item) -> bool {
    match item {
        Item::Compile { .. } => prev
            .diagnostics
            .iter()
            .any(|d| Item::from_diagnostic(d) == *item),
        Item::Block => prev.diagnostics.is_empty(),
        Item::Test { .. } => false,
    }
}

fn address(check: &Check) -> Option<(&str, String)> {
    let dir = check.dir.as_deref()?;
    let commit = check.culprit.as_ref()?;
    Some((dir, format!("aigit-test-fast:{}:{commit}", check.block)))
}

fn reconcile(repo: &Repo, config: &Config, old: &Results, next: &mut Results) -> Result<bool> {
    let mut changed = false;
    for check in &mut next.checks {
        let Some((dir, key)) = address(check) else {
            continue;
        };
        if check.notified && next.main == old.main {
            continue;
        }
        let commit = check.culprit.as_deref().unwrap();
        if old
            .checks
            .iter()
            .any(|c| c.notified && address(c) == address(check))
            && notify::confirm_tell(repo, dir, &key, &next.main)
        {
            check.notified = true;
            changed = true;
            continue;
        }
        let mut paths = repo.commit_paths(commit)?;
        crate::deliver::narrow_to_block(config, &check.block, &mut paths);
        let mut text = format!(
            "落地 {} 后快速编译失败，请检查 {}。",
            short_id(commit),
            check.command
        );
        for error in &check.diagnostics {
            text.push_str(&format!("\n{} {}", error.path, error.code));
        }
        check.notified = notify::send_tell(repo, dir, &key, &text, &paths, &next.main).is_ok();
        changed |= check.notified;
    }
    Ok(changed)
}
