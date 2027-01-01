//! 一圈清理的核心循环：供 `sweep`（自动）、`clean`（手动）、`clean -n`（预演）和 `du` 共用。

mod checks;
mod item;
mod log;
mod snapshot;
mod state_io;

use self::checks::LiveChecks;
use self::snapshot::Sample;
use self::state_io::{probe_state_stamp, save_state};
use crate::config::Config;
use crate::find::{self, DiscoverResult};
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::pending;
use crate::remove::{self, DiskWorkspace};
pub use crate::report::{CacheReport, CleanedItem, FailedItem, SweepOutcome, SweepReport};
use crate::space::SpaceTracker;
use crate::state;
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::fsutil::{self, DirMap};
use aigit_plugin_kit::git::WorktreeInfo;
use aigit_plugin_kit::platform;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

/// 一圈清理的选项。
#[derive(Debug, Clone, Default)]
pub struct SweepOptions {
    pub dry_run: bool,
    pub now_mode: bool,
    pub manual: bool,
    /// 非空时只在第 4 步动这些工作目录里的缓存，别的照量、照报。
    pub filter_dirs: Vec<PathBuf>,
}

/// 纯规划判断（供 `du` 复用，与 `clean -n` 走同一套排序与算线逻辑）。
pub fn evaluate_plan(
    measured: Vec<MeasuredCache>,
    cfg: &Config,
    held_map: &DirMap<bool>,
    tracker: &mut SpaceTracker,
    now_secs: i64,
) -> Vec<(MeasuredCache, Verdict)> {
    let mut items = measured;
    crate::build::order(&mut items, |m| m, cfg, tracker);
    let mut total_cache_bytes: u64 = items.iter().map(|m| m.bytes).sum();
    let mut out = Vec::with_capacity(items.len());
    for m in items {
        let held = m
            .candidate
            .scope
            .worktree()
            .and_then(|wt| held_map.get(wt).copied())
            .unwrap_or(false);
        let tight = tracker.make_room(&m.candidate)
            || tracker.is_cache_tight(&m.candidate.path, total_cache_bytes, cfg);
        let mut verdict = inuse::decide(&m, held, tight, false, cfg.idle, now_secs);
        if verdict.is_clean()
            && let Err(reason) = crate::build::acquire(&m.candidate)
        {
            verdict = Verdict::keep(reason);
        }
        if verdict.is_clean() {
            total_cache_bytes = total_cache_bytes.saturating_sub(m.bytes);
            tracker.record_freed(&m.candidate.path, m.bytes);
        }
        out.push((m, verdict));
    }
    out
}

fn validate_filter_dirs(discover: &DiscoverResult, raw_dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(raw_dirs.len());
    for d in raw_dirs {
        match discover
            .worktrees
            .iter()
            .find(|wt| fsutil::same_dir(&wt.path, d))
        {
            Some(wt) => out.push(wt.path.clone()),
            None => return err("no_dir", format!("{} 不是本仓库的工作目录", d.display())),
        }
    }
    Ok(out)
}

pub(super) struct SweepAcc {
    pub total_cache_bytes: u64,
    refreshed_sizes: Option<std::collections::HashMap<PathBuf, u64>>,
    pub cleaned: Vec<CleanedItem>,
    pub cleaned_paths: HashSet<String>,
    pub evicted: Vec<String>,
    pub kept: Vec<CacheReport>,
    pub failed: Vec<FailedItem>,
    pub failed_records: Vec<(String, String, Option<String>, u64)>,
    pub freed: u64,
}

impl SweepAcc {
    fn record_declaration_error(&mut self, dir: &std::path::Path, error: &str) {
        let path = dir.to_string_lossy();
        if !self.failed.iter().any(|failure| failure.path == path) {
            self.failed.push(FailedItem {
                path: path.into_owned(),
                error: error.into(),
            });
        }
    }
}

struct Plan {
    credit: Option<crate::budget::Credit>,
    common_id: Option<platform::FileIdentity>,
    cfg: Config,
    discover: DiscoverResult,
    filter_dirs: Vec<PathBuf>,
    samples: Vec<Sample>,
    scan: Option<crate::project::Scan>,
}

/// 一块工作目录缓存在一次取样中同时提供计量、私密路径和实删所需的树指纹。
fn discover_worktrees(
    repo: &Repo,
    worktrees: &[WorktreeInfo],
    cfg: &Config,
    scan: Option<&mut crate::project::Scan>,
    include_generated: bool,
    preview: bool,
) -> Result<(DiscoverResult, Vec<Sample>)> {
    let mut samples = Vec::new();
    let discover = find::discover(
        repo,
        worktrees,
        cfg,
        include_generated,
        scan,
        |wt, rules, matcher, mut scan| {
            let rows = crate::fileclass::inspect(wt, rules, matcher, None, |cache, private| {
                if preview {
                    Sample::preview(cache.clone(), scan.as_deref_mut(), private)
                } else {
                    Sample::take(cache.clone(), repo, scan.as_deref_mut(), private)
                }
            });
            for (cache, row) in wt.caches.iter().zip(rows) {
                if let Some(mut sample) = row {
                    sample.measured.candidate.protection = cache.protection.clone();
                    samples.push(sample);
                }
            }
        },
    )?;
    Ok((discover, samples))
}

pub(crate) fn measure_for_du(
    repo: &Repo,
    worktrees: &[WorktreeInfo],
    cfg: &Config,
    scan: &mut crate::project::Scan,
) -> Result<(DiscoverResult, Vec<MeasuredCache>)> {
    let (discover, samples) = discover_worktrees(repo, worktrees, cfg, Some(scan), true, true)?;
    let mut measured: Vec<_> = samples.into_iter().map(|s| s.measured).collect();
    measured.extend(
        discover
            .center_caches
            .iter()
            .filter_map(|c| crate::measure::measure_totals(c.clone(), Some(scan))),
    );
    Ok((discover, measured))
}

fn prepare(repo: &Repo, opts: &SweepOptions) -> Result<Plan> {
    let common_id = platform::file_identity(&repo.common_dir);
    let cfg = Config::load(repo)?;
    let credit = if opts.dry_run {
        crate::budget::read(&repo.state_dir)?
    } else {
        crate::budget::before_scan(&repo.state_dir, cfg.max_project_size.is_some())?
    };
    // 手动实删先在锁外取样，不能把旧样本算进锁内的项目总量。
    let mut scan = (cfg.max_project_size.is_some() && (opts.dry_run || !opts.manual))
        .then(crate::project::Scan::default);
    let worktrees = repo.worktrees()?;
    let (discover, samples, filter_dirs) =
        crate::project::Scan::discover(repo, &worktrees, scan.as_mut(), |mut scan| {
            let (discover, mut samples) = discover_worktrees(
                repo,
                &worktrees,
                &cfg,
                scan.as_deref_mut(),
                false,
                opts.dry_run,
            )?;
            let filter_dirs = validate_filter_dirs(&discover, &opts.filter_dirs)?;
            samples.extend(discover.center_caches.iter().filter_map(|c| {
                if opts.dry_run {
                    Sample::preview(c.clone(), scan.as_deref_mut(), None)
                } else {
                    Sample::take(c.clone(), repo, scan.as_deref_mut(), None)
                }
            }));
            Ok((discover, samples, filter_dirs))
        })?;
    Ok(Plan {
        credit,
        common_id,
        cfg,
        discover,
        filter_dirs,
        samples,
        scan,
    })
}

fn register_all_filesystems(
    repo: &Repo,
    discover: &DiscoverResult,
    samples: &[Sample],
    dry_run: bool,
) -> SpaceTracker {
    let mut tracker = SpaceTracker::new(dry_run);
    for wt in &discover.worktrees {
        tracker.register_path(&wt.path);
    }
    if repo.data_dir.is_dir() {
        tracker.register_path(&repo.data_dir);
    }
    for s in samples {
        tracker.register_cache(&s.measured);
    }
    tracker.register_path(&repo.common_dir);
    tracker
}

/// 执行一圈清理（自动 `sweep`、手动 `clean` 或 `clean -n`）。
pub fn run(repo: &Repo, opts: &SweepOptions) -> Result<SweepOutcome> {
    if opts.dry_run {
        return execute(repo, opts, prepare(repo, opts)?, None, now());
    }
    if opts.manual {
        return run_manual(repo, opts);
    }
    run_automatic(repo, opts)
}

fn run_manual(repo: &Repo, opts: &SweepOptions) -> Result<SweepOutcome> {
    let started_at = now();
    let clock = Instant::now();
    // 保留锁外计划。有另一圈先落盘时，旧计划直接作废。
    let before = probe_state_stamp(&repo.state_dir)?;
    let plan = prepare(repo, opts);
    crate::testhook::pause("before_sweep_lock");
    let disk = DiskWorkspace::open_or_create(&repo.state_dir).map_err(remove::map_error)?;
    let Some(lock) = disk.try_lock().map_err(remove::map_error)? else {
        return Ok(SweepOutcome::Busy);
    };
    let _handoff = pending::Handoff::new(repo, lock);
    if before != probe_state_stamp(disk.state_dir())? {
        return Ok(SweepOutcome::Busy);
    }
    let result = execute_locked(repo, opts, &disk, plan, started_at);
    write_log(
        repo,
        started_at,
        if opts.now_mode { "clean_now" } else { "clean" },
        clock,
        &result,
    );
    result
}

fn run_automatic(repo: &Repo, opts: &SweepOptions) -> Result<SweepOutcome> {
    let disk = DiskWorkspace::open_or_create(&repo.state_dir).map_err(remove::map_error)?;
    let source = std::env::var("AIGIT_DISK_SWEEP_TRIGGER").ok();
    // 只有直接调用 sweep 才带来新请求。事件进程和接续轮都在领已有的待办。
    let mut direct = !matches!(source.as_deref(), Some("event" | "pending"));
    let mut previous = None;
    loop {
        crate::testhook::pause("before_sweep_lock");
        let lock = match disk.try_lock().map_err(remove::map_error)? {
            Some(lock) => lock,
            None => {
                if direct {
                    pending::mark(repo)?;
                    direct = false;
                }
                let Some(lock) = disk.try_lock().map_err(remove::map_error)? else {
                    return previous.unwrap_or(Ok(SweepOutcome::Busy));
                };
                lock
            }
        };
        // 从决定启动到拿到锁，另一圈可能已接手。持锁复核，仍要接续中断留下的 sweeping。
        if direct || pending::due(repo) {
            aigit_plugin_kit::git::clear_queries();
            // 先取走待办再开始采样，保证本轮覆盖已接手的所有事件。
            let pending = pending::begin(repo, &lock)?;
            let started_at = now();
            let clock = Instant::now();
            let trigger = if previous.is_none() && source.as_deref() == Some("event") {
                "event"
            } else if pending || previous.is_some() {
                "pending"
            } else {
                "sweep"
            };
            let result = execute_locked(repo, opts, &disk, prepare(repo, opts), started_at);
            write_log(repo, started_at, trigger, clock, &result);
            pending::finish(repo)?;
            previous = Some(result);
        }
        // 即使旧任务已由别处处理，持锁检查期间也可能收到下一份待办。
        crate::testhook::pause("before_sweep_unlock");
        drop(lock);
        crate::testhook::pause("after_sweep_unlock");
        if !pending::exists(repo) {
            return previous.unwrap_or(Ok(SweepOutcome::Busy));
        }
        direct = false;
    }
}

fn write_log(
    repo: &Repo,
    started_at: i64,
    trigger: &str,
    clock: Instant,
    result: &Result<SweepOutcome>,
) {
    if let Err(e) = log::append(repo, started_at, trigger, clock.elapsed(), result) {
        aigit_plugin_kit::warn!(code = e.code, "写清理日志失败：{}", e.message);
    }
}

fn execute_locked(
    repo: &Repo,
    opts: &SweepOptions,
    disk: &DiskWorkspace,
    plan: Result<Plan>,
    started_at: i64,
) -> Result<SweepOutcome> {
    let result = disk
        .prepare_workspace()
        .map_err(remove::map_error)
        .and(plan)
        .and_then(|plan| execute(repo, opts, plan, Some(disk), started_at));
    match result {
        Err(e) if e.is_code("round_changed") => Ok(SweepOutcome::Busy),
        Err(e) => {
            if !opts.manual
                && remove::check_optional_regular_file(&repo.state_path(), "disk/state.json")
                    .is_ok()
            {
                let _ = state::record_round_failure(&repo.state_path(), &e.message, started_at);
            }
            Err(e)
        }
        done => done,
    }
}

fn execute(
    repo: &Repo,
    opts: &SweepOptions,
    plan: Plan,
    disk: Option<&DiskWorkspace>,
    started_at: i64,
) -> Result<SweepOutcome> {
    let Plan {
        credit,
        common_id,
        cfg,
        discover,
        filter_dirs,
        mut samples,
        scan,
    } = plan;
    let cfg = &cfg;
    let mut tracker = register_all_filesystems(repo, &discover, &samples, opts.dry_run);
    let mut scan_stats = serde_json::Value::Null;
    if cfg.max_project_size.is_some() {
        let roots = discover.worktrees.iter().map(|wt| &wt.path);
        let caches = samples.iter().map(|s| &s.measured.candidate.path);
        let (usage, stats) =
            scan.unwrap_or_default()
                .complete(repo, roots, caches, disk.is_some())?;
        tracker.project = Some(usage);
        scan_stats = stats;
    }
    tracker.build_goal = crate::budget::goal(
        repo,
        cfg,
        credit.as_ref(),
        tracker.project.as_ref(),
        samples.iter().map(|s| &s.measured),
    );
    crate::build::order(&mut samples, |s| &s.measured, cfg, &tracker);
    let discovered_paths: HashSet<String> = samples
        .iter()
        .map(|s| s.measured.candidate.path.to_string_lossy().into_owned())
        .collect();
    let mut acc = SweepAcc {
        total_cache_bytes: samples.iter().map(|s| s.measured.bytes).sum(),
        refreshed_sizes: None,
        cleaned: Vec::new(),
        cleaned_paths: HashSet::new(),
        evicted: Vec::new(),
        kept: Vec::new(),
        failed: Vec::new(),
        failed_records: Vec::new(),
        freed: 0,
    };

    for wt in &discover.worktrees {
        if let Some(error) = &wt.declaration_error {
            acc.record_declaration_error(&wt.path, error);
        }
    }
    let mut checks = LiveChecks::new();
    checks.review.common_id = common_id;
    let mut interrupted_at = None;
    for (idx, sample) in samples.iter().enumerate() {
        checks.begin_item();
        let result = item::process_one(
            repo,
            cfg,
            opts,
            &filter_dirs,
            sample.clone(),
            &samples,
            disk,
            &mut tracker,
            &mut checks,
            &mut acc,
        );
        if let Err(error) = result {
            if !error.is_code("round_changed") {
                return Err(error);
            }
            interrupted_at = Some(idx);
            break;
        }
    }
    if interrupted_at.is_none() && checks.review.check_config(repo, cfg).is_err() {
        interrupted_at = Some(samples.len());
    }

    let mut outcome = finish_execute(
        opts,
        cfg,
        &filter_dirs,
        samples.len(),
        interrupted_at,
        disk,
        &mut tracker,
        &discovered_paths,
        acc,
        started_at,
    )?;
    if !scan_stats.is_null()
        && let SweepOutcome::Done(report) | SweepOutcome::PartialBusy(report) = &mut outcome
    {
        report.project["scan"] = scan_stats;
    }
    if let Some(disk) = disk
        && matches!(outcome, SweepOutcome::Done(_))
    {
        let project = tracker
            .project
            .as_ref()
            .map(|u| u.bytes)
            .zip(cfg.max_project_size);
        crate::budget::reconcile(disk.state_dir(), credit, project)?;
    }
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn finish_execute(
    opts: &SweepOptions,
    cfg: &Config,
    filter_dirs: &[PathBuf],
    total_samples: usize,
    interrupted_at: Option<usize>,
    disk: Option<&DiskWorkspace>,
    tracker: &mut SpaceTracker,
    discovered_paths: &HashSet<String>,
    acc: SweepAcc,
    started_at: i64,
) -> Result<SweepOutcome> {
    if let Some(stop_idx) = interrupted_at {
        if acc.cleaned.is_empty() && acc.failed.is_empty() {
            return Ok(SweepOutcome::Busy);
        }
        let tight = tracker.is_any_tight(acc.total_cache_bytes, cfg);
        let remaining_count =
            acc.kept.len() + acc.failed_records.len() + total_samples.saturating_sub(stop_idx);
        if let Some(disk) = disk {
            save_state(
                disk,
                cfg,
                tracker,
                discovered_paths,
                &acc,
                remaining_count,
                started_at,
                false,
            )?;
        }
        return Ok(SweepOutcome::PartialBusy(SweepReport {
            project: crate::project::report(
                tracker.project.as_ref().map(|u| u.bytes),
                cfg.max_project_size,
            ),
            dry_run: opts.dry_run,
            cleaned: acc.cleaned,
            kept: acc.kept,
            failed: acc.failed,
            freed: acc.freed,
            tight,
            exhausted: false,
        }));
    }

    let tight = tracker.is_any_tight(acc.total_cache_bytes, cfg);
    let exhausted = tight && filter_dirs.is_empty();
    if let Some(disk) = disk {
        save_state(
            disk,
            cfg,
            tracker,
            discovered_paths,
            &acc,
            acc.kept.len() + acc.failed_records.len(),
            started_at,
            exhausted,
        )?;
    }

    Ok(SweepOutcome::Done(SweepReport {
        project: crate::project::report(
            tracker.project.as_ref().map(|u| u.bytes),
            cfg.max_project_size,
        ),
        dry_run: opts.dry_run,
        cleaned: acc.cleaned,
        kept: acc.kept,
        failed: acc.failed,
        freed: acc.freed,
        tight,
        exhausted,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_test_kit::TestRepo;
    use std::fs;
    use std::time::{Duration, SystemTime};

    #[test]
    fn tight_sweep_cleans_old_center_cache_and_writes_state() {
        let tr = TestRepo::scratch("aigit-disk", "unified-sweep");
        fs::create_dir_all(&tr.repo).unwrap();
        tr.git(&tr.repo, &["init", "-q"]);
        tr.git(&tr.repo, &["config", "user.email", "t@example.com"]);
        tr.git(&tr.repo, &["config", "user.name", "tester"]);
        fs::write(tr.repo.join("README.md"), "hi\n").unwrap();
        tr.git(&tr.repo, &["add", "README.md"]);
        tr.git(&tr.repo, &["commit", "-qm", "init"]);

        let cache = tr.data_dir().join("demo/target");
        fs::create_dir_all(cache.join("debug")).unwrap();
        fs::write(
            cache.join("CACHEDIR.TAG"),
            crate::find::CACHEDIR_TAG_SIGNATURE,
        )
        .unwrap();
        fs::write(cache.join("debug/bin.o"), vec![0u8; 4096]).unwrap();
        let old = SystemTime::now() - Duration::from_secs(20_000);
        for p in [
            cache.join("debug/bin.o"),
            cache.join("debug"),
            cache.join("CACHEDIR.TAG"),
            cache.clone(),
        ] {
            let _ = fs::File::open(&p).and_then(|f| f.set_modified(old));
        }

        tr.git(&tr.repo, &["config", "aigit-disk.minFree", "100%"]);
        let repo = Repo::discover(&tr.repo).unwrap();
        let SweepOutcome::Done(report) = run(
            &repo,
            &SweepOptions {
                manual: true,
                ..Default::default()
            },
        )
        .unwrap() else {
            panic!("expected Done");
        };
        assert_eq!(report.cleaned.len(), 1, "{report:?}");
        assert!(!cache.exists());
        assert!(repo.state_path().is_file());
    }
}
