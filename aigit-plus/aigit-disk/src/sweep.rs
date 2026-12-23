//! 一圈清理的核心循环：供 `sweep`（自动）、`clean`（手动）、`clean -n`（预演）和 `du` 共用。

mod checks;
mod snapshot;
mod state_io;

use self::checks::LiveChecks;
use self::snapshot::Sample;
use self::state_io::{probe_state_stamp, save_state};
use crate::config::Config;
use crate::find::{CacheWhy, DiscoverResult, discover_all};
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::remove::{self, DiskWorkspace};
pub use crate::report::{CacheReport, CleanedItem, FailedItem, SweepOutcome, SweepReport};
use crate::space::SpaceTracker;
use crate::state;
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::fsutil::{self, DirMap};
use aigit_plugin_kit::platform::{self, ProcessTable};
use std::collections::HashSet;
use std::path::PathBuf;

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
    pub cleaned: Vec<CleanedItem>,
    pub cleaned_paths: HashSet<String>,
    pub kept: Vec<CacheReport>,
    pub failed: Vec<FailedItem>,
    pub failed_records: Vec<(String, String, Option<String>, u64)>,
    pub freed: u64,
}

struct Plan {
    cfg: Config,
    discover: DiscoverResult,
    filter_dirs: Vec<PathBuf>,
    samples: Vec<Sample>,
}

enum ItemStep {
    Continue,
    Changed,
}

fn prepare(repo: &Repo, opts: &SweepOptions) -> Result<Plan> {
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

#[allow(clippy::too_many_arguments)]
fn evaluate_single(
    repo: &Repo,
    cfg: &Config,
    opts: &SweepOptions,
    m: &MeasuredCache,
    total_cache_bytes: u64,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    force_fresh: bool,
    request_permission: bool,
) -> Result<Verdict> {
    let allow_no_procs = opts.manual && !opts.now_mode;
    let held = match m.candidate.scope.worktree() {
        Some(wt) => checks.held_for(wt, force_fresh)?,
        None => false,
    };
    let tight_or_now =
        opts.now_mode || tracker.is_cache_tight(&m.candidate.path, total_cache_bytes, cfg);
    if m.candidate.is_symlink || m.has_mount || m.candidate.has_worktree || held {
        return Ok(inuse::decide(
            m,
            None,
            &HashSet::new(),
            held,
            tight_or_now,
            allow_no_procs,
            cfg.idle,
            now(),
        ));
    }
    let now_secs = now();
    let idle_i64 = i64::try_from(cfg.idle).unwrap_or(i64::MAX);
    if !tight_or_now && now_secs.saturating_sub(m.written) < idle_i64 {
        return Ok(Verdict::Keep {
            reason: inuse::REASON_RECENT,
            pids: Vec::new(),
        });
    }
    if opts.now_mode && !force_fresh && !opts.dry_run {
        // A real `--now` clean performs its process check immediately before
        // removal. Deferring the query avoids asking for access when planning
        // later rejects the candidate and avoids two prompts for one item.
        return Ok(Verdict::Clean);
    }
    let (procs, ignored) =
        checks.ensure_procs(repo, force_fresh, opts.now_mode && request_permission)?;
    Ok(inuse::decide(
        m,
        procs,
        ignored,
        held,
        tight_or_now,
        allow_no_procs,
        cfg.idle,
        now_secs,
    ))
}

fn map_verify_res(res: Result<()>) -> Result<ItemStep> {
    match res {
        Ok(()) => Ok(ItemStep::Continue),
        Err(e) if e.is_code("changed") => Ok(ItemStep::Changed),
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_before_delete(
    repo: &Repo,
    cfg: &Config,
    sample: &Sample,
    verified_total: bool,
    all_samples: &[Sample],
    checks: &mut LiveChecks,
    acc: &SweepAcc,
) -> Result<ItemStep> {
    if verified_total {
        crate::testhook::pause("before_size_verify");
        for current in all_samples {
            let cur_str = current.measured.candidate.path.to_string_lossy();
            if !acc.cleaned_paths.contains(cur_str.as_ref())
                && matches!(
                    map_verify_res(checks.review.verify(repo, cfg, current))?,
                    ItemStep::Changed
                )
            {
                return Ok(ItemStep::Changed);
            }
        }
    }
    map_verify_res(checks.review.verify(repo, cfg, sample))
}

#[allow(clippy::too_many_arguments)]
fn process_one(
    repo: &Repo,
    cfg: &Config,
    opts: &SweepOptions,
    filter_dirs: &[PathBuf],
    sample: Sample,
    verified_total: bool,
    all_samples: &[Sample],
    disk: Option<&DiskWorkspace>,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    acc: &mut SweepAcc,
) -> Result<ItemStep> {
    let m = &sample.measured;
    let in_scope = filter_dirs.is_empty()
        || m.candidate
            .scope
            .worktree()
            .is_some_and(|wt| filter_dirs.iter().any(|f| fsutil::same_dir(wt, f)));
    let verdict = evaluate_single(
        repo,
        cfg,
        opts,
        m,
        acc.total_cache_bytes,
        tracker,
        checks,
        false,
        in_scope,
    )?;
    if !in_scope || !verdict.is_clean() {
        acc.kept.push(CacheReport::from_measured(m, &verdict));
        return Ok(ItemStep::Continue);
    }

    let path_str = m.candidate.path.to_string_lossy().into_owned();
    if opts.dry_run {
        acc.cleaned.push(CleanedItem {
            path: path_str,
            bytes: m.bytes,
        });
        acc.freed = acc.freed.saturating_add(m.bytes);
        acc.total_cache_bytes = acc.total_cache_bytes.saturating_sub(m.bytes);
        tracker.record_freed(&m.candidate.path, m.bytes);
        return Ok(ItemStep::Continue);
    }

    let disk = disk.expect("non-dry-run sweep holds disk workspace");
    if matches!(
        verify_before_delete(repo, cfg, &sample, verified_total, all_samples, checks, acc)?,
        ItemStep::Changed
    ) {
        return Ok(ItemStep::Changed);
    }
    crate::testhook::pause("after_review_verify");
    if !sample.same_root(repo) {
        return Ok(ItemStep::Changed);
    }
    checks.invalidate();
    let fresh_verdict = evaluate_single(
        repo,
        cfg,
        opts,
        m,
        acc.total_cache_bytes,
        tracker,
        checks,
        true,
        true,
    )?;
    if !fresh_verdict.is_clean() {
        acc.kept.push(CacheReport::from_measured(m, &fresh_verdict));
        return Ok(ItemStep::Continue);
    }
    if !sample.same_root(repo) {
        return Ok(ItemStep::Changed);
    }
    let Some(scope_root) = sample.scope_root(repo) else {
        return Ok(ItemStep::Changed);
    };
    let rm_res = remove::remove_cache_in_scope(
        disk.state_dir(),
        &m.candidate.path,
        Some(scope_root),
        m.candidate.why == CacheWhy::Tag,
    );
    apply_remove_result(rm_res, m, path_str, tracker, checks, acc)
}

fn apply_remove_result(
    rm_res: std::result::Result<remove::RemoveMethod, remove::RemoveError>,
    m: &MeasuredCache,
    path_str: String,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    acc: &mut SweepAcc,
) -> Result<ItemStep> {
    match rm_res {
        Ok(remove::RemoveMethod::Changed) => return Ok(ItemStep::Changed),
        Ok(_) => {
            acc.cleaned_paths.insert(path_str.clone());
            acc.cleaned.push(CleanedItem {
                path: path_str,
                bytes: m.bytes,
            });
            acc.freed = acc.freed.saturating_add(m.bytes);
            acc.total_cache_bytes = acc.total_cache_bytes.saturating_sub(m.bytes);
            tracker.record_freed(&m.candidate.path, m.bytes);
            checks.invalidate();
            if acc.cleaned.len() == 1 {
                crate::testhook::pause("after_one_cleaned");
            }
        }
        Err(e @ remove::RemoveError::UnsafePath(_)) => return Err(remove::map_error(e)),
        Err(remove::RemoveError::Io(e)) => {
            let err_msg = e.to_string();
            let dir = m
                .candidate
                .scope
                .worktree()
                .map(|p| p.to_string_lossy().into_owned());
            acc.failed.push(FailedItem {
                path: path_str.clone(),
                error: err_msg.clone(),
            });
            acc.failed_records.push((path_str, err_msg, dir, m.bytes));
        }
    }
    Ok(ItemStep::Continue)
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

    let started_at = now();
    if opts.dry_run {
        return execute(repo, opts, prepare(repo, opts)?, None, started_at);
    }

    // 锁外扫盘、持锁复核并清理；同一时间窗内先落盘的另一圈优先，迟到失败不覆盖其状态。
    let before = probe_state_stamp(&repo.state_dir)?;
    let plan = prepare(repo, opts);
    crate::testhook::pause("before_sweep_lock");
    let disk = DiskWorkspace::open_or_create(&repo.state_dir).map_err(remove::map_error)?;
    let Some(_lock) = disk.try_lock().map_err(remove::map_error)? else {
        return Ok(SweepOutcome::Busy);
    };
    if before != probe_state_stamp(disk.state_dir())? {
        return Ok(SweepOutcome::Busy);
    }
    let result = disk
        .prepare_workspace()
        .map_err(remove::map_error)
        .and(plan)
        .and_then(|plan| execute(repo, opts, plan, Some(&disk), started_at));
    match result {
        Err(e) if e.is_code("changed") => Ok(SweepOutcome::Busy),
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
        cleaned: Vec::new(),
        cleaned_paths: HashSet::new(),
        kept: Vec::new(),
        failed: Vec::new(),
        failed_records: Vec::new(),
        freed: 0,
    };

    let verified_total = !opts.dry_run
        && cfg
            .max_size
            .is_some_and(|limit| acc.total_cache_bytes > limit);
    let mut checks = LiveChecks::new();
    checks.review.check_config(repo, cfg)?;
    let mut interrupted_at: Option<usize> = None;
    for (idx, sample) in samples.iter().enumerate() {
        checks.begin_item();
        if matches!(
            process_one(
                repo,
                cfg,
                opts,
                &filter_dirs,
                sample.clone(),
                verified_total,
                &samples,
                disk,
                &mut tracker,
                &mut checks,
                &mut acc,
            )?,
            ItemStep::Changed
        ) {
            interrupted_at = Some(idx);
            break;
        }
    }

    if interrupted_at.is_none()
        && let Err(e) = checks.review.check_config(repo, cfg)
    {
        if e.is_code("changed") {
            interrupted_at = Some(samples.len());
        } else {
            return Err(e);
        }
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
            acc.kept.len() + acc.failed.len() + total_samples.saturating_sub(stop_idx);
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
            acc.kept.len() + acc.failed.len(),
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
        let partial = platform::read_process_table().is_ok_and(|table| table.skipped > 0);
        assert_eq!(
            report.cleaned.len(),
            if partial { 0 } else { 1 },
            "{report:?}"
        );
        assert_eq!(cache.exists(), partial);
        if partial {
            assert_eq!(report.kept[0].reason, Some(inuse::REASON_NO_PROCS));
        }
        assert!(repo.state_path().is_file());
    }
}
