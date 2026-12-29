//! Compile on a separate checkout while the slow worker is busy. A result is
//! usable only at the exact commit, definition and environment observed.
use crate::bisect::{EvalCtx, ItemProbe, ProbeOutcome};
use crate::config::{Config, Mode, TestUnit};
use crate::git::Repo;
use crate::hash::{push_field, sha256_hex};
use crate::item::Item;
use crate::records::Attempt;
use crate::runner::RunOutcome;
use crate::state::{StateDb, WorkerLock};
use crate::{Result, worker};
use aigit_plugin_kit::diagnostics::{Check, Results};
use aigit_plugin_kit::fsutil::write_private_atomic;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod environment;
mod publish;
mod review;
mod shared;
pub(crate) use environment::CargoEnvironment;
pub use review::review;
pub(crate) use shared::external_cargo_config;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<Attempt>,
}

impl Observation {
    pub(crate) fn into_run_outcome(self) -> RunOutcome {
        RunOutcome {
            attempt: self.attempt.map(Arc::new),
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

pub(super) fn main_repo(fast_repo: &Repo) -> Repo {
    let mut r = fast_repo.clone();
    if let Some(parent) = fast_repo.state_dir.parent() {
        r.state_dir = parent.to_path_buf();
    }
    r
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
        let main = repo.main_commit()?;
        let pending_fast = StateDb::open_if_exists(&repo.state_dir)?
            .map(|db| {
                Ok::<bool, crate::Error>(
                    db.any_pending_fast_failures(config)?
                        || main.as_deref().is_some_and(|m| {
                            crate::deliver::has_tells_work(&db, config, m, true).unwrap_or(false)
                        }),
                )
            })
            .transpose()?
            .unwrap_or(false);
        if main.as_deref() == Some(&previous.main)
            && previous.definition == config.fingerprint
            && !pending_fast
            && snapshot.environment
                == environment::Inputs::round(config, &dir.join("work"))?.snapshot()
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

pub(crate) fn configured(repo: &Repo, mut config: Config) -> Result<(Config, Vec<TestUnit>)> {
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

/// Wait for the same checkout as the background worker. Resolve the request
/// inside the lock, without promoting an old baseline to the latest snapshot.
pub fn lookup(repo: &Repo, commit: &str, block: &str) -> Result<Observation> {
    worker::fast_round(repo, |fast, db, config, main| {
        let (config, units) = configured(fast, config)?;
        let Some(unit) = units.iter().find(|unit| unit.key == config.fast_key(block)) else {
            return crate::err("fast_disabled", format!("没有启用快速检查 {block}"));
        };
        if !matches!(commit.len(), 40 | 64)
            || !commit.bytes().all(|b| b.is_ascii_hexdigit())
            || repo.commit(commit)?.as_deref() != Some(commit)
            || !repo.is_ancestor(commit, main)?
        {
            return crate::err("fast_commit", "请指定主干历史中的完整提交号");
        }
        let inputs = environment::Inputs::single(&config, unit)?;
        let mut ctx = EvalCtx::new(fast, db, &config, commit);
        inputs.select(&mut ctx, unit);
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
    observe_commit_with_sharing(repo, block_key, commit, true)
}

pub(crate) fn observe_commit_with_sharing(
    repo: &Repo,
    block_key: &str,
    commit: &str,
    share: bool,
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
    let (mut fast_cfg, units) = configured(&fast, Config::load(&fast)?)?;
    let Some(unit) = units
        .into_iter()
        .find(|u| u.key == fast_cfg.fast_key(block_key))
    else {
        db.clear_finished()?;
        return Ok(None);
    };
    fast_cfg.share_fast &= share;
    let inputs = environment::Inputs::single(&fast_cfg, &unit)?;
    let mut ctx = EvalCtx::new(&fast, &db, &fast_cfg, commit);
    inputs.select(&mut ctx, &unit);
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
    let shared = shared::CheckRun::for_unit(ctx, unit, commit)?;
    let (result, reused) = if let Some(shared) = shared {
        shared.observe(|| observe_uncached(ctx, unit, commit))?
    } else {
        (observe_uncached(ctx, unit, commit)?, false)
    };
    if !result.not_run && !result.timed_out {
        fs::create_dir_all(dir)?;
        write_private_atomic(&path, &serde_json::to_vec(&result)?, false, false)?;
    }
    Ok((result, reused))
}

fn observe_uncached(ctx: &mut EvalCtx<'_>, unit: &TestUnit, commit: &str) -> Result<Observation> {
    let outcome = ctx.eval(unit, commit, "compiling", false)?.outcome;
    Ok(Observation {
        ok: true,
        main: commit.into(),
        definition: ctx.config.fingerprint.clone(),
        environment: ctx.fast_environment.clone().unwrap(),
        timed_out: outcome.timed_out,
        not_run: outcome.not_run,
        built_targets: outcome.built_targets,
        output_tail: outcome.output_tail,
        system: outcome.system.map(|system| *system),
        attempt: outcome.attempt.as_deref().cloned(),
        check: Check {
            block: unit.key.clone(),
            command: unit.cmd.clone(),
            passed: outcome.passed,
            diagnostics: outcome.diagnostics,
            ..Check::default()
        },
    })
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
    worker::fast_round(repo, publish::publish_latest)
}
