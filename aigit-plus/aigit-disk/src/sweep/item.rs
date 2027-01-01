//! Per-cache decisions and deletion under the workspace lock.

use super::{SweepAcc, SweepOptions, checks::LiveChecks, snapshot::Sample};
use crate::config::Config;
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::remove::{self, DiskWorkspace};
use crate::report::{CacheReport, CleanedItem, FailedItem};
use crate::space::SpaceTracker;
use crate::{Repo, Result, now};
use aigit_plugin_kit::fsutil;
use std::collections::HashMap;
use std::path::PathBuf;

/// 先用不花钱的条件判断，要清时才去问 `aigit hold`。
fn evaluate_single(
    cfg: &Config,
    opts: &SweepOptions,
    m: &MeasuredCache,
    total_cache_bytes: u64,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    force_fresh: bool,
) -> Result<Verdict> {
    let tight = tracker.make_room(&m.candidate)
        || tracker.is_cache_tight(&m.candidate.path, total_cache_bytes, cfg);
    let verdict = |held| inuse::decide(m, held, tight, opts.now_mode, cfg.idle, now());
    let first = verdict(false);
    match m.candidate.scope.worktree() {
        Some(wt) if first.is_clean() => Ok(verdict(checks.held_for(wt, force_fresh)?)),
        _ => Ok(first),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn process_one(
    repo: &Repo,
    cfg: &Config,
    opts: &SweepOptions,
    filter_dirs: &[PathBuf],
    mut sample: Sample,
    all_samples: &[Sample],
    disk: Option<&DiskWorkspace>,
    tracker: &mut SpaceTracker,
    checks: &mut LiveChecks,
    acc: &mut SweepAcc,
) -> Result<()> {
    let m = &sample.measured;
    let in_scope = filter_dirs.is_empty()
        || m.candidate
            .scope
            .worktree()
            .is_some_and(|wt| filter_dirs.iter().any(|f| fsutil::same_dir(wt, f)));
    let verdict = evaluate_single(cfg, opts, m, acc.total_cache_bytes, tracker, checks, false)?;
    if !in_scope || !verdict.is_clean() {
        acc.kept.push(CacheReport::from_measured(m, &verdict));
        return Ok(());
    }

    let path_str = m.candidate.path.to_string_lossy().into_owned();
    if opts.dry_run {
        if let Err(reason) = crate::build::acquire(&m.candidate) {
            return keep(acc, m, reason);
        }
        acc.cleaned.push(CleanedItem {
            path: path_str,
            bytes: m.bytes,
        });
        acc.freed = acc.freed.saturating_add(m.bytes);
        acc.total_cache_bytes = acc.total_cache_bytes.saturating_sub(m.bytes);
        tracker.record_freed(&m.candidate.path, m.bytes);
        return Ok(());
    }

    let disk = disk.expect("non-dry-run sweep holds disk workspace");
    if acc.refreshed_sizes.is_none()
        && !opts.now_mode
        && (tracker.over_budget(acc.total_cache_bytes, cfg) || tracker.make_room(&m.candidate))
        && !tracker.is_filesystem_tight(&m.candidate.path, cfg)
    {
        crate::testhook::pause("before_size_verify");
        // 复核只使用此刻重读的计量结果，绝不沿用排序时的数据。
        let mut scan = cfg
            .max_project_size
            .map(|_| crate::project::Scan::default());
        refresh_total(repo, &sample, all_samples, acc, scan.as_mut());
        if let Some(scan) = scan {
            let worktrees = repo.worktrees()?;
            tracker.project = Some(scan.finish(
                repo,
                worktrees.iter().map(|wt| &wt.path),
                all_samples.iter().map(|s| &s.measured.candidate.path),
            )?);
            if tracker.build_goal.is_some() {
                tracker.build_goal = crate::budget::goal(
                    repo,
                    cfg,
                    crate::budget::read(&repo.state_dir)?.as_ref(),
                    tracker.project.as_ref(),
                    all_samples.iter().map(|s| &s.measured),
                );
            }
        }
    }
    let build_lock = match crate::build::acquire(&sample.measured.candidate) {
        Ok(guard) => guard,
        Err(reason) => return keep(acc, &sample.measured, reason),
    };
    if let Err(error) = checks.review.verify(repo, cfg, &mut sample) {
        let reason = match error.code.as_ref() {
            "changed" => inuse::REASON_CHANGED,
            "locked" => inuse::REASON_LOCKED,
            "private" => inuse::REASON_PRIVATE,
            "keep" => "keep",
            "declaration_error" => {
                acc.record_declaration_error(
                    sample
                        .measured
                        .candidate
                        .scope
                        .worktree()
                        .expect("worktree declaration"),
                    &error.message,
                );
                inuse::REASON_DECLARATION
            }
            _ => return Err(error),
        };
        return keep(acc, &sample.measured, reason);
    }
    let m = &sample.measured;
    crate::testhook::pause("after_review_verify");
    checks.review.check_config(repo, cfg)?;
    if sample.locked_now() {
        return keep(acc, m, inuse::REASON_LOCKED);
    }
    if !sample.same_root(repo) {
        return keep(acc, m, inuse::REASON_CHANGED);
    }
    // same_root 已核实工作目录和管理目录。最后一次占位检查必须和改名在同一把锁里。
    let work_lock = if let Some(gitdir) = sample.worktree_git_dir() {
        let Some(lock) = inuse::try_worktree_lock(gitdir)? else {
            return keep(acc, m, inuse::REASON_WORKTREE_BUSY);
        };
        Some(lock)
    } else {
        None
    };
    checks.invalidate();
    let fresh_verdict =
        evaluate_single(cfg, opts, m, acc.total_cache_bytes, tracker, checks, true)?;
    if !fresh_verdict.is_clean() {
        acc.kept.push(CacheReport::from_measured(m, &fresh_verdict));
        return Ok(());
    }
    if !sample.same_root(repo) || !crate::build::matches_entry(&m.candidate) {
        return keep(acc, m, inuse::REASON_CHANGED);
    }
    let Some(scope_root) = sample.scope_root(repo) else {
        return keep(acc, m, inuse::REASON_CHANGED);
    };
    let rm_res = remove::remove_cache_in_scope(
        disk.state_dir(),
        &m.candidate.path,
        Some(scope_root),
        m.candidate.why.requires_tag(),
        |slot| {
            drop(work_lock);
            drop(build_lock);
            crate::testhook::pause("after_cache_rename");
            remove::remove_tree_nofollow(slot)
        },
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
) -> Result<()> {
    match rm_res {
        Ok(remove::RemoveMethod::Changed) => return keep(acc, m, inuse::REASON_CHANGED),
        Ok(_) => {
            if matches!(m.candidate.scope, crate::find::CacheScope::Build { .. }) {
                acc.evicted.push(path_str.clone());
            }
            acc.cleaned_paths.insert(path_str.clone());
            acc.cleaned.push(CleanedItem {
                path: path_str,
                bytes: m.bytes,
            });
            acc.freed = acc.freed.saturating_add(m.bytes);
            let accounted = acc
                .refreshed_sizes
                .as_ref()
                .and_then(|sizes| sizes.get(&m.candidate.path))
                .copied()
                .unwrap_or(m.bytes);
            acc.total_cache_bytes = acc.total_cache_bytes.saturating_sub(accounted);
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
    Ok(())
}

fn keep(acc: &mut SweepAcc, m: &MeasuredCache, reason: &'static str) -> Result<()> {
    acc.kept
        .push(CacheReport::from_measured(m, &Verdict::keep(reason)));
    Ok(())
}

/// Recount bytes once, without treating changes elsewhere as a deletion veto.
/// Removed blocks contribute zero; unverified paths never authorize deletion.
fn refresh_total(
    repo: &Repo,
    sample: &Sample,
    all_samples: &[Sample],
    acc: &mut SweepAcc,
    mut scan: Option<&mut crate::project::Scan>,
) {
    let sizes: HashMap<_, _> = all_samples
        .iter()
        .filter(|other| {
            !acc.cleaned_paths
                .contains(other.measured.candidate.path.to_string_lossy().as_ref())
        })
        .map(|other| {
            let m = &other.measured;
            let bytes = if scan.is_none() && m.candidate.path == sample.measured.candidate.path {
                m.bytes
            } else {
                other.remeasure_bytes(repo, scan.as_deref_mut())
            };
            (m.candidate.path.clone(), bytes)
        })
        .collect();
    acc.total_cache_bytes = sizes.values().sum();
    acc.refreshed_sizes = Some(sizes);
}
