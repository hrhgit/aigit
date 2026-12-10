//! 一圈清理的核心循环：供 `sweep`（自动）、`clean`（手动）、`clean -n`（预演）和 `du` 共用。

use crate::config::Config;
use crate::find::{DiscoverResult, discover_all};
use crate::inuse::{self, Verdict};
use crate::measure::{MeasuredCache, measure_cache};
use crate::remove;
pub use crate::report::{CacheReport, CleanedItem, FailedItem, SweepOutcome, SweepReport};
use crate::space::SpaceTracker;
use crate::state::{self, CacheSummary, FsRecord, KeptSummary, LastRun, STATE_VERSION, State};
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::fsutil::{self, DirMap};
use aigit_plugin_kit::platform::{self, ProcessTable};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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

/// 验证并解析 `clean <工作目录>…` 传入的目录参数。
fn validate_filter_dirs(discover: &DiscoverResult, raw_dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(raw_dirs.len());
    for d in raw_dirs {
        let matched = discover
            .worktrees
            .iter()
            .find(|wt| fsutil::same_dir(&wt.path, d));
        match matched {
            Some(wt) => out.push(wt.path.clone()),
            None => {
                return err("no_dir", format!("{} 不是本仓库的工作目录", d.display()));
            }
        }
    }
    Ok(out)
}

struct LiveChecks {
    /// 当前正在处理的缓存块序号：用于区分缓存值是不是“为这一块刚取的”。
    seq: u64,
    procs: Option<(Option<ProcessTable>, u64)>,
    ignored: HashSet<u32>,
    held: DirMap<(bool, u64)>,
}

impl LiveChecks {
    fn new() -> Self {
        Self {
            seq: 0,
            procs: None,
            ignored: HashSet::new(),
            held: DirMap::new(),
        }
    }

    fn begin_item(&mut self) {
        self.seq = self.seq.saturating_add(1);
    }

    fn invalidate(&mut self) {
        self.procs = None;
        self.ignored.clear();
        self.held = DirMap::new();
    }

    fn ensure_procs(&mut self, need_fresh: bool) -> (Option<&ProcessTable>, &HashSet<u32>) {
        self.ensure_procs_with(need_fresh, platform::list_processes)
    }

    fn ensure_procs_with<F>(
        &mut self,
        need_fresh: bool,
        fetch: F,
    ) -> (Option<&ProcessTable>, &HashSet<u32>)
    where
        F: FnOnce() -> Option<ProcessTable>,
    {
        let is_fresh = self.procs.as_ref().is_some_and(|(_, s)| *s == self.seq);
        if self.procs.is_none() || (need_fresh && !is_fresh) {
            let table = fetch();
            self.ignored = table
                .as_ref()
                .map(|t| inuse::ancestor_pids(t, std::process::id()))
                .unwrap_or_default();
            self.procs = Some((table, self.seq));
        }
        (
            self.procs.as_ref().and_then(|(t, _)| t.as_ref()),
            &self.ignored,
        )
    }

    fn held_for(&mut self, wt: &Path, need_fresh: bool) -> Result<bool> {
        self.held_for_with(wt, need_fresh, inuse::is_worktree_held)
    }

    fn held_for_with<F>(&mut self, wt: &Path, need_fresh: bool, fetch: F) -> Result<bool>
    where
        F: FnOnce(&Path) -> Result<bool>,
    {
        if let Some(&(h, s)) = self.held.get(wt)
            && (!need_fresh || s == self.seq)
        {
            return Ok(h);
        }
        let h = fetch(wt)?;
        self.held.insert(wt.to_path_buf(), (h, self.seq));
        Ok(h)
    }
}

struct SweepAcc {
    total_cache_bytes: u64,
    cleaned: Vec<CleanedItem>,
    cleaned_paths: HashSet<String>,
    kept: Vec<CacheReport>,
    failed: Vec<FailedItem>,
    failed_records: Vec<(String, String, Option<String>, u64)>,
    freed: u64,
}

fn measure_sorted(discover: &DiscoverResult) -> Vec<MeasuredCache> {
    let mut measured = Vec::new();
    for wt in &discover.worktrees {
        for c in &wt.caches {
            if let Some(m) = measure_cache(c.clone()) {
                measured.push(m);
            }
        }
    }
    for c in &discover.center_caches {
        if let Some(m) = measure_cache(c.clone()) {
            measured.push(m);
        }
    }
    measured.sort_by(|a, b| {
        a.written
            .cmp(&b.written)
            .then_with(|| a.candidate.path.cmp(&b.candidate.path))
    });
    measured
}

fn register_all_filesystems(
    repo: &Repo,
    discover: &DiscoverResult,
    measured: &[MeasuredCache],
    dry_run: bool,
) -> SpaceTracker {
    let mut tracker = SpaceTracker::new(dry_run);
    for wt in &discover.worktrees {
        tracker.register_path(&wt.path);
    }
    if repo.data_dir.is_dir() {
        tracker.register_path(&repo.data_dir);
    }
    for m in measured {
        tracker.register_path(&m.candidate.path);
    }
    tracker.register_path(&repo.common_dir);
    tracker
}

#[allow(clippy::too_many_arguments)]
fn evaluate_single(
    cfg: &Config,
    opts: &SweepOptions,
    m: &MeasuredCache,
    total_cache_bytes: u64,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    force_fresh: bool,
) -> Result<Verdict> {
    let allow_no_procs = opts.manual && !opts.now_mode;
    let held = match m.candidate.scope.worktree() {
        Some(wt) => checks.held_for(wt, force_fresh)?,
        None => false,
    };
    let tight_or_now =
        opts.now_mode || tracker.is_cache_tight(&m.candidate.path, total_cache_bytes, cfg);
    let (procs, ignored) = checks.ensure_procs(force_fresh);
    Ok(inuse::decide(
        m,
        procs,
        ignored,
        held,
        tight_or_now,
        allow_no_procs,
        cfg.idle,
        now(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn process_one(
    repo: &Repo,
    cfg: &Config,
    opts: &SweepOptions,
    filter_dirs: &[PathBuf],
    m: MeasuredCache,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    acc: &mut SweepAcc,
) -> Result<()> {
    let in_scope = filter_dirs.is_empty()
        || m.candidate
            .scope
            .worktree()
            .is_some_and(|wt| filter_dirs.iter().any(|f| fsutil::same_dir(wt, f)));
    let verdict = evaluate_single(cfg, opts, &m, acc.total_cache_bytes, tracker, checks, false)?;
    if !in_scope || !verdict.is_clean() {
        acc.kept.push(CacheReport::from_measured(&m, &verdict));
        return Ok(());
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
        return Ok(());
    }

    // 真动手前当场重取占位和进程表，判断和动手之间不隔着别的缓存的删除时间。
    let fresh_verdict =
        evaluate_single(cfg, opts, &m, acc.total_cache_bytes, tracker, checks, true)?;
    if !fresh_verdict.is_clean() {
        acc.kept
            .push(CacheReport::from_measured(&m, &fresh_verdict));
        return Ok(());
    }

    match remove::remove_cache(&m.candidate.path, &repo.trash_dir()) {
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
        }
        Err(e) => {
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
    Ok(())
}

/// 执行一圈清理（自动 `sweep`、手动 `clean` 或 `clean -n`）。
pub fn run(repo: &Repo, cfg: &Config, opts: &SweepOptions) -> Result<SweepOutcome> {
    let has_procs = platform::supports_process_table();
    if !has_procs {
        if !opts.manual {
            return Ok(SweepOutcome::SkippedNoProcs);
        }
        if opts.now_mode {
            return err(
                "unsupported",
                "这个系统上看不到进程，无法判断此刻有没有人在用，不支持 --now",
            );
        }
    }

    let _lock = if opts.dry_run {
        None
    } else {
        match fsutil::try_lock_exclusive(&repo.lock_path())? {
            Some(l) => Some(l),
            None => return Ok(SweepOutcome::Busy),
        }
    };

    if !opts.dry_run {
        remove::empty_trash(&repo.trash_dir());
    }

    let started_at = now();
    let discover = discover_all(repo, cfg)?;
    let filter_dirs = validate_filter_dirs(&discover, &opts.filter_dirs)?;
    let measured = measure_sorted(&discover);
    let mut tracker = register_all_filesystems(repo, &discover, &measured, opts.dry_run);
    let discovered_paths: HashSet<String> = measured
        .iter()
        .map(|m| m.candidate.path.to_string_lossy().into_owned())
        .collect();
    let mut acc = SweepAcc {
        total_cache_bytes: measured.iter().map(|m| m.bytes).sum(),
        cleaned: Vec::new(),
        cleaned_paths: HashSet::new(),
        kept: Vec::new(),
        failed: Vec::new(),
        failed_records: Vec::new(),
        freed: 0,
    };

    let mut checks = LiveChecks::new();
    for m in measured {
        checks.begin_item();
        process_one(
            repo,
            cfg,
            opts,
            &filter_dirs,
            m,
            &mut tracker,
            &mut checks,
            &mut acc,
        )?;
    }

    let tight = tracker.is_any_tight(acc.total_cache_bytes, cfg);
    let exhausted = tight && filter_dirs.is_empty();
    if !opts.dry_run {
        save_state(
            repo,
            cfg,
            &mut tracker,
            &discovered_paths,
            &acc,
            started_at,
            exhausted,
        )?;
    }

    Ok(SweepOutcome::Done(SweepReport {
        dry_run: opts.dry_run,
        no_procs_notice: !has_procs,
        cleaned: acc.cleaned,
        kept: acc.kept,
        failed: acc.failed,
        freed: acc.freed,
        tight,
        exhausted,
    }))
}

fn save_state(
    repo: &Repo,
    cfg: &Config,
    tracker: &mut SpaceTracker,
    discovered_paths: &HashSet<String>,
    acc: &SweepAcc,
    started_at: i64,
    exhausted: bool,
) -> Result<()> {
    let prev = state::read(&repo.state_path())
        .ok()
        .flatten()
        .unwrap_or_default();
    let fail_tuples: Vec<(String, String, Option<String>)> = acc
        .failed_records
        .iter()
        .map(|(p, e, d, _)| (p.clone(), e.clone(), d.clone()))
        .collect();
    let failures = state::update_failures(
        &prev.failures,
        discovered_paths,
        &acc.cleaned_paths,
        &fail_tuples,
        started_at,
    );
    let top_kept = build_top_kept(&acc.kept, &acc.failed_records);
    let filesystems: Vec<FsRecord> = tracker
        .snapshots(cfg)
        .into_iter()
        .map(|s| FsRecord {
            path: s.path.to_string_lossy().into_owned(),
        })
        .collect();
    let next_state = State {
        version: STATE_VERSION,
        last: Some(LastRun {
            time: started_at,
            cleaned: acc.cleaned.len(),
            freed: acc.freed,
            exhausted,
            top_kept,
        }),
        caches: CacheSummary {
            count: acc.kept.len() + acc.failed.len(),
            bytes: acc.total_cache_bytes,
        },
        filesystems,
        failures,
        round_failure: None,
    };
    state::write(&repo.state_path(), &next_state)
}

fn build_top_kept(
    kept: &[CacheReport],
    failed: &[(String, String, Option<String>, u64)],
) -> Vec<KeptSummary> {
    let mut items: Vec<KeptSummary> = kept
        .iter()
        .map(|k| KeptSummary {
            path: k.path.clone(),
            bytes: k.bytes,
            reason: inuse::describe_reason(k.reason, &k.pids),
        })
        .collect();
    for (path, err, _, bytes) in failed {
        items.push(KeptSummary {
            path: path.clone(),
            bytes: *bytes,
            reason: format!("删除失败：{err}"),
        });
    }
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    items.truncate(5);
    items
}

#[cfg(test)]
mod tests {
    use super::LiveChecks;
    use aigit_plugin_kit::platform::ProcessTable;
    use std::path::Path;

    fn empty_procs() -> Option<ProcessTable> {
        Some(ProcessTable {
            procs: Vec::new(),
            skipped: 0,
        })
    }

    #[test]
    fn live_checks_skips_redundant_fetch_within_same_item() {
        let mut checks = LiveChecks::new();
        let (mut proc_calls, mut held_calls) = (0usize, 0usize);
        let (wt1, wt2) = (Path::new("/tmp/wt-live-1"), Path::new("/tmp/wt-live-2"));
        let check = |c: &mut LiveChecks, wt: &Path, fresh: bool, pc: &mut usize, hc: &mut usize| {
            let _ = c.ensure_procs_with(fresh, || {
                *pc += 1;
                empty_procs()
            });
            assert!(
                !c.held_for_with(wt, fresh, |_| {
                    *hc += 1;
                    Ok(false)
                })
                .unwrap()
            );
        };

        // 第 1 块：头一次判断刚取过，接着动手前 need_fresh=true 不再白取第二遍。
        checks.begin_item();
        check(&mut checks, wt1, false, &mut proc_calls, &mut held_calls);
        check(&mut checks, wt1, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (1, 1));

        // 删完第 1 块后 invalidate，第 2 块同样只取 1 遍。
        checks.invalidate();
        checks.begin_item();
        check(&mut checks, wt1, false, &mut proc_calls, &mut held_calls);
        check(&mut checks, wt1, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (2, 2));

        // 第 2 块未删进入第 3 块（不同目录 wt2）：
        // 头一次复用进程表、新取 wt2 占位；动手前只重取进程表，wt2 占位不重取。
        checks.begin_item();
        check(&mut checks, wt2, false, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (2, 3));
        check(&mut checks, wt2, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (3, 3));
    }
}
