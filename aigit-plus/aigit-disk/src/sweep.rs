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
use crate::find::{DiscoverResult, discover_all};
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::pending;
use crate::remove::{self, DiskWorkspace};
pub use crate::report::{CacheReport, CleanedItem, FailedItem, SweepOutcome, SweepReport};
use crate::space::SpaceTracker;
use crate::state;
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::fsutil::{self, DirMap};
use aigit_plugin_kit::platform::{self, ProcessTable};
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
    procs: Option<&ProcessTable>,
    held_map: &DirMap<bool>,
    tracker: &mut SpaceTracker,
    allow_no_procs: bool,
    now_secs: i64,
) -> Vec<(MeasuredCache, Verdict)> {
    let mut items = measured;
    items.sort_by(|a, b| {
        a.written
            .cmp(&b.written)
            .then_with(|| a.candidate.path.cmp(&b.candidate.path))
    });
    let ignored_pids = procs
        .map(|t| inuse::ancestor_pids(t, std::process::id()))
        .unwrap_or_default();
    let mut total_cache_bytes: u64 = items.iter().map(|m| m.bytes).sum();
    let mut out = Vec::with_capacity(items.len());
    for m in items {
        let held = m
            .candidate
            .scope
            .worktree()
            .and_then(|wt| held_map.get(wt).copied())
            .unwrap_or(false);
        let tight = tracker.is_cache_tight(&m.candidate.path, total_cache_bytes, cfg);
        let verdict = inuse::decide(
            &m,
            procs,
            &ignored_pids,
            held,
            tight,
            allow_no_procs,
            cfg.idle,
            now_secs,
        );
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
    common_id: Option<platform::FileIdentity>,
    cfg: Config,
    discover: DiscoverResult,
    filter_dirs: Vec<PathBuf>,
    samples: Vec<Sample>,
}

fn prepare(repo: &Repo, opts: &SweepOptions) -> Result<Plan> {
    let common_id = platform::file_identity(&repo.common_dir);
    let cfg = Config::load(repo)?;
    let discover = discover_all(repo, &cfg)?;
    let filter_dirs = validate_filter_dirs(&discover, &opts.filter_dirs)?;
    let mut samples: Vec<_> = discover
        .worktrees
        .iter()
        .flat_map(|wt| &wt.caches)
        .chain(&discover.center_caches)
        .filter_map(|c| Sample::take(c.clone(), repo))
        .collect();
    samples.sort_by(|a, b| {
        a.measured
            .written
            .cmp(&b.measured.written)
            .then_with(|| a.measured.candidate.path.cmp(&b.measured.candidate.path))
    });
    Ok(Plan {
        common_id,
        cfg,
        discover,
        filter_dirs,
        samples,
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
        tracker.register_path(&s.measured.candidate.path);
    }
    tracker.register_path(&repo.common_dir);
    tracker
}

/// 执行一圈清理（自动 `sweep`、手动 `clean` 或 `clean -n`）。
pub fn run(repo: &Repo, opts: &SweepOptions) -> Result<SweepOutcome> {
    let process_probe = platform::probe_process_table();
    let has_procs = process_probe.is_ok();
    if !has_procs {
        if !opts.manual {
            return Ok(SweepOutcome::SkippedNoProcs);
        }
        if opts.now_mode && matches!(process_probe, Err(platform::ProcessIssue::Unsupported)) {
            return err(
                "unsupported",
                "这个系统上看不到进程，无法判断此刻有没有人在用，不支持 --now",
            );
        }
    }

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
    let mut previous = None;
    loop {
        crate::testhook::pause("before_sweep_lock");
        let lock = match disk.try_lock().map_err(remove::map_error)? {
            Some(lock) => lock,
            None => {
                pending::mark(repo)?;
                let Some(lock) = disk.try_lock().map_err(remove::map_error)? else {
                    return previous.unwrap_or(Ok(SweepOutcome::Busy));
                };
                lock
            }
        };
        // Consume the marker before taking any measurements, so the resulting
        // plan starts after every event covered by the marker.
        let sweeping = repo.state_dir.join("sweeping");
        let interrupted = sweeping.exists();
        std::fs::File::create_new(&sweeping).or_else(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                std::fs::File::open(&sweeping)
            } else {
                Err(e)
            }
        })?;
        let pending = pending::take(repo)?;
        let started_at = now();
        let clock = Instant::now();
        let trigger = if interrupted || previous.is_some() || pending && std::env::var("AIGIT_DISK_SWEEP_TRIGGER").as_deref() != Ok("event") {
            "pending"
        } else if std::env::var("AIGIT_DISK_SWEEP_TRIGGER").as_deref() == Ok("event") {
            "event"
        } else {
            "sweep"
        };
        let result = execute_locked(repo, opts, &disk, prepare(repo, opts), started_at);
        write_log(repo, started_at, trigger, clock, &result);
        std::fs::remove_file(sweeping)?;
        crate::testhook::pause("before_sweep_unlock");
        drop(lock);
        crate::testhook::pause("after_sweep_unlock");
        if !pending::exists(repo) {
            return result;
        }
        previous = Some(result);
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
        eprintln!("写清理日志失败：{}", e.message);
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
        common_id,
        cfg,
        discover,
        filter_dirs,
        samples,
    } = plan;
    let cfg = &cfg;
    let mut tracker = register_all_filesystems(repo, &discover, &samples, opts.dry_run);
    let discovered_paths: HashSet<String> = samples
        .iter()
        .map(|s| s.measured.candidate.path.to_string_lossy().into_owned())
        .collect();
    let mut acc = SweepAcc {
        total_cache_bytes: samples.iter().map(|s| s.measured.bytes).sum(),
        refreshed_sizes: None,
        cleaned: Vec::new(),
        cleaned_paths: HashSet::new(),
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

    finish_execute(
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
    )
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
            dry_run: opts.dry_run,
            no_procs_notice: !platform::supports_process_table(),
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
        dry_run: opts.dry_run,
        no_procs_notice: !platform::supports_process_table(),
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
    use aigit_plugin_kit::testing::TestRepo;
    use std::fs;
    use std::time::{Duration, SystemTime};

    #[test]
    fn sweep_cleans_idle_center_cache_and_writes_state() {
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
