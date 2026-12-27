//! Per-cache decisions and deletion under the workspace lock.

use super::{SweepAcc, SweepOptions, checks::LiveChecks, snapshot::Sample};
use crate::config::Config;
use crate::find::CacheWhy;
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::remove::{self, DiskWorkspace};
use crate::report::{CacheReport, CleanedItem, FailedItem};
use crate::space::SpaceTracker;
use crate::{Repo, Result, now};
use aigit_plugin_kit::fsutil;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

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
    if let Some(reason) = inuse::protection_reason(&m.candidate) {
        return Ok(Verdict::keep(reason));
    }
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

    let disk = disk.expect("non-dry-run sweep holds disk workspace");
    if acc.refreshed_sizes.is_none()
        && !opts.now_mode
        && now().saturating_sub(m.written) < i64::try_from(cfg.idle).unwrap_or(i64::MAX)
        && cfg
            .max_size
            .is_some_and(|limit| acc.total_cache_bytes > limit)
        && !tracker.is_filesystem_tight(&m.candidate.path, cfg)
    {
        crate::testhook::pause("before_size_verify");
        refresh_total(repo, &sample, all_samples, acc);
    }
    if let Err(error) = checks.review.verify(repo, cfg, &mut sample) {
        let reason = match error.code.as_ref() {
            "changed" => inuse::REASON_CHANGED,
            "locked" => inuse::REASON_LOCKED,
            "private" => inuse::REASON_PRIVATE,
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
        return Ok(());
    }
    if !sample.same_root(repo) {
        return keep(acc, m, inuse::REASON_CHANGED);
    }
    let Some(scope_root) = sample.scope_root(repo) else {
        return keep(acc, m, inuse::REASON_CHANGED);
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
) -> Result<()> {
    match rm_res {
        Ok(remove::RemoveMethod::Changed) => return keep(acc, m, inuse::REASON_CHANGED),
        Ok(_) => {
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
fn refresh_total(repo: &Repo, sample: &Sample, all_samples: &[Sample], acc: &mut SweepAcc) {
    let sizes: HashMap<_, _> = all_samples
        .iter()
        .filter(|other| {
            !acc.cleaned_paths
                .contains(other.measured.candidate.path.to_string_lossy().as_ref())
        })
        .map(|other| {
            let m = &other.measured;
            let bytes = if m.candidate.path == sample.measured.candidate.path {
                m.bytes
            } else {
                other.remeasure_bytes(repo)
            };
            (m.candidate.path.clone(), bytes)
        })
        .collect();
    acc.total_cache_bytes = sizes.values().sum();
    acc.refreshed_sizes = Some(sizes);
}
