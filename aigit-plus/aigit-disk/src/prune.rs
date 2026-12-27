//! `aigit disk prune`：回收做完、内容已全在主干里的整个工作目录（只手动，保留分支）。

use crate::config::{Config, PruneExpire};
use crate::inuse::{self, REASON_CWD, REASON_HELD, REASON_WORKTREE, Verdict};
use crate::measure;
use crate::prune_exec::{
    check_clean_and_not_busy, not_in_trunk_entry, recheck_before_remove, remove_worktree,
};
use crate::prune_guard::{
    VerifiedWorktree, is_symlink_path, lexical_with_canon_parent, verify_linked_worktree,
};
use crate::prune_ignored::{IgnoredOk, check_ignored_and_caches};
use crate::prune_report::{
    PruneDirEntry, PruneOutcome, PruneReport, REASON_GENERATED_UNPROVEN, REASON_LOCKED,
    REASON_MAIN, REASON_OPEN_CHANGE, format_prune_message,
};
use crate::prune_stage;
use crate::remove;
use crate::trunk;
use crate::{Repo, Result, err, format_age, now};
use aigit_plugin_kit::fsutil::{self, DirMap, normalize_path};
use aigit_plugin_kit::git::{self, WorktreeInfo};
use aigit_plugin_kit::platform::{self, ProcessTable};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// `aigit disk prune` 的运行选项。
#[derive(Debug, Clone)]
pub struct PruneOptions {
    pub dry_run: bool,
    pub expire: PruneExpire,
    /// 只有命令行显式指定 `--expire now` 时，才允许尝试管理员授权。
    pub request_permission: bool,
    /// 非空时只检查这些指定的工作目录；为空时看全部工作目录。
    pub filter_dirs: Vec<PathBuf>,
    /// 本次命令的启动目录（用于识别当前命令是否就站在这个工作目录里）。
    pub start: PathBuf,
}

enum EvalResult {
    Eligible {
        verified: VerifiedWorktree,
        head_oid: Option<String>,
        ignored: IgnoredOk,
        written: i64,
        freed: u64,
    },
    Keep(PruneDirEntry),
}

pub(crate) struct LivePruneState {
    procs: Option<Option<ProcessTable>>,
    ignored_pids: HashSet<u32>,
    changes: Option<DirMap<Option<String>>>,
    request_permission: bool,
}

impl LivePruneState {
    fn new(request_permission: bool) -> Self {
        let mut ignored_pids = HashSet::new();
        ignored_pids.insert(std::process::id());
        Self {
            procs: None,
            ignored_pids,
            changes: None,
            request_permission,
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.procs = None;
        self.changes = None;
    }

    fn procs(&mut self, repo: &Repo) -> Result<Option<&ProcessTable>> {
        if self.procs.is_none() {
            self.procs = Some(crate::process::read_for_cleanup(
                repo,
                self.request_permission,
            )?);
        }
        Ok(self.procs.as_ref().and_then(Option::as_ref))
    }

    fn changes(&mut self, repo: &Repo) -> Result<&DirMap<Option<String>>> {
        if self.changes.is_none() {
            self.changes = Some(trunk::query_aigit_changes(repo)?);
        }
        Ok(self.changes.as_ref().expect("populated"))
    }
}

/// 执行一次 `aigit disk prune`。
pub fn run(repo: &Repo, cfg: &Config, opts: &PruneOptions) -> Result<PruneOutcome> {
    let process_probe = platform::probe_process_table();
    if matches!(process_probe, Err(platform::ProcessIssue::Unsupported)) && opts.expire.is_now() {
        return err(
            "unsupported",
            "这个系统上看不到进程，无法判断此刻有没有人在用，不支持 --expire now",
        );
    }

    let (disk, _lock) = if opts.dry_run {
        (None, None)
    } else {
        let disk =
            remove::DiskWorkspace::open_or_create(&repo.state_dir).map_err(remove::map_error)?;
        let Some(lock) = disk.try_lock().map_err(remove::map_error)? else {
            return Ok(PruneOutcome::Busy);
        };
        let handoff = crate::pending::Handoff::new(repo, lock);
        disk.prepare_workspace().map_err(remove::map_error)?;
        (Some(disk), Some(handoff))
    };

    let notes = if opts.dry_run {
        Vec::new()
    } else {
        prune_stage::recover_interrupted_locked(&repo.state_dir, &repo.common_dir)
    };

    let all_wts = repo.worktrees()?;
    let existing_wts: Vec<WorktreeInfo> = all_wts
        .iter()
        .filter(|wt| wt.path.is_dir())
        .cloned()
        .collect();
    let targets = resolve_targets(&existing_wts, &opts.filter_dirs)?;
    let all_wt_norms: Vec<PathBuf> = all_wts.iter().map(|wt| normalize_path(&wt.path)).collect();
    let main_commit = repo.main_commit()?;
    let start_norm = normalize_path(&opts.start);

    let mut live = LivePruneState::new(opts.request_permission);
    let mut entries = Vec::with_capacity(targets.len());
    let mut total_freed = 0u64;

    for wt in &targets {
        let entry = process_worktree(
            repo,
            cfg,
            opts,
            wt,
            &all_wt_norms,
            main_commit.as_deref(),
            &start_norm,
            disk.as_ref(),
            &mut live,
            opts.expire.is_now(),
        )?;
        if entry.verdict == "prune" {
            total_freed = total_freed.saturating_add(entry.freed);
        }
        entries.push(entry);
    }

    let skipped_procs = live
        .procs
        .as_ref()
        .and_then(Option::as_ref)
        .map(|t| t.skipped);

    Ok(PruneOutcome::Done(PruneReport {
        dry_run: opts.dry_run,
        expire: opts.expire.raw.clone(),
        no_procs_notice: matches!(process_probe, Err(platform::ProcessIssue::Unsupported)),
        dirs: entries,
        freed: total_freed,
        skipped_procs,
        notes,
    }))
}

fn resolve_targets(
    existing_wts: &[WorktreeInfo],
    raw_dirs: &[PathBuf],
) -> Result<Vec<WorktreeInfo>> {
    if raw_dirs.is_empty() {
        return Ok(existing_wts.to_vec());
    }
    let mut out: Vec<WorktreeInfo> = Vec::with_capacity(raw_dirs.len());
    let mut seen_keys: Vec<PathBuf> = Vec::with_capacity(raw_dirs.len());
    for d in raw_dirs {
        let key = lexical_with_canon_parent(d);
        let direct = existing_wts
            .iter()
            .find(|wt| lexical_with_canon_parent(&wt.path) == key);
        let matched = match direct {
            Some(wt) => wt,
            None if is_symlink_path(d) => {
                return err(
                    "no_dir",
                    format!("{} 是软链接，不是本仓库的工作目录", d.display()),
                );
            }
            None => {
                let Some(wt) = existing_wts
                    .iter()
                    .find(|wt| !is_symlink_path(&wt.path) && fsutil::same_dir(&wt.path, d))
                else {
                    return err("no_dir", format!("{} 不是本仓库的工作目录", d.display()));
                };
                wt
            }
        };
        let matched_key = lexical_with_canon_parent(&matched.path);
        if !seen_keys.contains(&matched_key) {
            seen_keys.push(matched_key);
            out.push(matched.clone());
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn process_worktree(
    repo: &Repo,
    cfg: &Config,
    opts: &PruneOptions,
    wt: &WorktreeInfo,
    all_wt_norms: &[PathBuf],
    main_commit: Option<&str>,
    start_norm: &Path,
    disk: Option<&remove::DiskWorkspace>,
    live: &mut LivePruneState,
    require_processes: bool,
) -> Result<PruneDirEntry> {
    let branch = short_branch(wt.branch.as_deref());
    let dir_str = wt.path.to_string_lossy().into_owned();
    let (verified, mut head_oid, mut ignored, written, freed) = match evaluate_worktree(
        repo,
        cfg,
        opts,
        wt,
        branch.as_deref(),
        all_wt_norms,
        main_commit,
        start_norm,
        live,
        require_processes,
    )? {
        EvalResult::Eligible {
            verified,
            head_oid,
            ignored,
            written,
            freed,
        } => (verified, head_oid, ignored, written, freed),
        EvalResult::Keep(entry) => return Ok(entry),
    };

    if opts.dry_run {
        return Ok(PruneDirEntry::pruned_entry(
            dir_str,
            branch.clone(),
            false,
            written,
            freed,
            format_prune_message(branch.as_deref(), true),
        ));
    }

    if let Some(keep) = recheck_before_remove(
        repo,
        cfg,
        wt,
        &verified,
        &mut head_oid,
        &mut ignored,
        &branch,
        all_wt_norms,
        main_commit,
        start_norm,
        live,
        require_processes,
    )? {
        return Ok(keep);
    }
    let removed = remove_worktree(
        repo,
        cfg,
        wt,
        &verified,
        head_oid.as_deref(),
        main_commit,
        &branch,
        all_wt_norms,
        ignored,
        disk.expect("non-dry-run prune holds disk workspace"),
    )?;
    if let Err(mut entry) = removed {
        entry.written.get_or_insert(written);
        return Ok(entry);
    }

    live.invalidate();
    Ok(PruneDirEntry::pruned_entry(
        dir_str,
        branch.clone(),
        true,
        written,
        freed,
        format_prune_message(branch.as_deref(), false),
    ))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_worktree(
    repo: &Repo,
    cfg: &Config,
    opts: &PruneOptions,
    wt: &WorktreeInfo,
    branch: Option<&str>,
    all_wt_norms: &[PathBuf],
    main_commit: Option<&str>,
    start_norm: &Path,
    live: &mut LivePruneState,
    require_processes: bool,
) -> Result<EvalResult> {
    let dir_str = wt.path.to_string_lossy().into_owned();
    let branch_owned = branch.map(str::to_string);

    // 条件 1：不是主检出，没被锁住，身份双向核实无软链接替换，且不包含其它工作目录。
    let verified = match check_static_guards(repo, wt, &dir_str, &branch_owned, all_wt_norms) {
        Ok(v) => v,
        Err(keep) => return Ok(EvalResult::Keep(*keep)),
    };
    if opts.dry_run && prune_stage::has_pending_for(&repo.state_dir, &wt.path, &verified.admin_dir)
    {
        return Ok(EvalResult::Keep(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_GENERATED_UNPROVEN,
            "上次回收在移出生成物后中断，尚有未恢复的暂存文件，请先运行不带 -n 的 prune 自动恢复并重判",
        )));
    }
    // 条件 2：没有开着的改动、没被 hold 占着、没有进程在里面。
    if let Some(keep) = check_active_signals(
        repo,
        wt,
        branch,
        start_norm,
        live,
        require_processes,
        !opts.request_permission,
    )? {
        return Ok(EvalResult::Keep(keep));
    }
    // 条件 3：没有进行中的 git 操作，且工作区干净（含索引暂存与跳过标记检查）。
    if let Some(keep) =
        check_clean_and_not_busy(&wt.path, &verified.admin_dir, &dir_str, &branch_owned)?
    {
        return Ok(EvalResult::Keep(keep));
    }
    // 条件 4：内容全在主干里（与 du 共用同一判断）。
    let head_oid = git::resolve_ref_fast(&verified.admin_dir, &repo.common_dir, "HEAD");
    if !trunk::is_content_in_trunk(repo, &wt.path, main_commit)? {
        return Ok(EvalResult::Keep(not_in_trunk_entry(
            &dir_str,
            &branch_owned,
            main_commit,
        )));
    }
    // 条件 5：被忽略文件只能是可清缓存或有依据的生成物。
    let ignored = match check_ignored_and_caches(wt, cfg, &dir_str, &branch_owned, all_wt_norms)? {
        Ok(ignored) => ignored,
        Err(keep) => return Ok(EvalResult::Keep(keep)),
    };
    let scan = &ignored.scan;
    // 条件 6：非缓存/非生成物文件和 git 管理目录最近写入时间早于 --expire。
    let mut skip_mtime: Vec<PathBuf> = scan.caches.iter().map(|c| c.path.clone()).collect();
    skip_mtime.extend(scan.generated.iter().map(|g| g.abs.clone()));
    let written = measure::last_touched_time(&wt.path, &skip_mtime);
    let now_secs = now();
    if is_too_recent(written, now_secs, &opts.expire) {
        let mut entry = PruneDirEntry::keep(
            dir_str,
            branch_owned,
            inuse::REASON_RECENT,
            format!(
                "最近写过（{}），未超过 {}",
                format_age(now_secs, written),
                opts.expire.raw
            ),
        );
        entry.written = Some(written);
        return Ok(EvalResult::Keep(entry));
    }

    // For a real explicit `--expire now`, defer the process snapshot until the
    // final pre-removal check so an administrator prompt cannot appear for a
    // directory that already failed a later eligibility rule.
    if opts.dry_run
        && opts.request_permission
        && let Some(keep) =
            check_active_signals(repo, wt, branch, start_norm, live, require_processes, true)?
    {
        return Ok(EvalResult::Keep(keep));
    }

    let freed = measure::measure_path_excluding(&wt.path, &[]).bytes;
    Ok(EvalResult::Eligible {
        verified,
        head_oid,
        ignored,
        written,
        freed,
    })
}

fn check_static_guards(
    repo: &Repo,
    wt: &WorktreeInfo,
    dir_str: &str,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
) -> std::result::Result<VerifiedWorktree, Box<PruneDirEntry>> {
    if wt.is_main {
        return Err(Box::new(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_MAIN,
            "主检出目录不能删除",
        )));
    }
    if wt.locked {
        let msg = match &wt.lock_reason {
            Some(r) => format!("已被 git worktree lock 锁住（{r}）"),
            None => "已被 git worktree lock 锁住".into(),
        };
        return Err(Box::new(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_LOCKED,
            msg,
        )));
    }
    let verified =
        verify_linked_worktree(&repo.common_dir, &wt.path).map_err(|(reason, msg)| {
            Box::new(PruneDirEntry::keep(dir_str, branch.clone(), reason, msg))
        })?;
    let wt_norm = normalize_path(&wt.path);
    if all_wt_norms
        .iter()
        .any(|other| other != &wt_norm && other.starts_with(&wt_norm))
    {
        return Err(Box::new(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_WORKTREE,
            "里面包含本仓库的另一个工作目录，不动",
        )));
    }
    Ok(verified)
}

pub(crate) fn check_active_signals(
    repo: &Repo,
    wt: &WorktreeInfo,
    branch: Option<&str>,
    start_norm: &Path,
    live: &mut LivePruneState,
    require_processes: bool,
    check_processes: bool,
) -> Result<Option<PruneDirEntry>> {
    let dir_str = wt.path.to_string_lossy().into_owned();
    let branch_owned = branch.map(str::to_string);
    let changes = live.changes(repo)?;
    if let Some(change_id) = changes.get(&wt.path).cloned().flatten() {
        let mut entry = PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_OPEN_CHANGE,
            format!("有进行中的改动 {change_id}"),
        );
        entry.change = Some(change_id);
        return Ok(Some(entry));
    }

    if inuse::is_worktree_held(&wt.path)? {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_HELD,
            inuse::describe_reason(Some(REASON_HELD), &[]),
        )));
    }

    let wt_norm = normalize_path(&wt.path);
    if start_norm.starts_with(&wt_norm) {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_CWD,
            "当前命令就在这个工作目录里运行",
        )));
    }
    if !check_processes {
        return Ok(None);
    }

    let now_secs = now();
    let ignored_pids = live.ignored_pids.clone();
    let process_table = live.procs(repo)?;
    if let Some(table) = process_table {
        if table.skipped > 0 {
            return Ok(Some(PruneDirEntry::keep(
                dir_str,
                branch_owned,
                inuse::REASON_NO_PROCS,
                inuse::describe_reason(Some(inuse::REASON_NO_PROCS), &[]),
            )));
        }
        if let Some(Verdict::Keep { reason, pids }) =
            inuse::check_dir_processes(&wt.path, &wt.path, table, &ignored_pids, None, now_secs)
        {
            let msg = if reason == REASON_CWD {
                let pid_list: Vec<String> = pids.iter().map(u32::to_string).collect();
                format!("有进程当前目录在里面（pid {}）", pid_list.join("、"))
            } else {
                inuse::describe_reason(Some(reason), &pids)
            };
            let mut entry = PruneDirEntry::keep(dir_str, branch_owned, reason, msg);
            entry.pids = pids;
            return Ok(Some(entry));
        }
    } else if require_processes {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            inuse::REASON_NO_PROCS,
            inuse::describe_reason(Some(inuse::REASON_NO_PROCS), &[]),
        )));
    }
    Ok(None)
}

fn short_branch(raw: Option<&str>) -> Option<String> {
    raw.map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string())
}

/// 纯函数：按 `--expire` 判断最近一次写入时间是否还太新。
pub fn is_too_recent(written: i64, now_secs: i64, expire: &PruneExpire) -> bool {
    if expire.is_now() {
        return false;
    }
    let limit = i64::try_from(expire.secs).unwrap_or(i64::MAX);
    now_secs.saturating_sub(written) < limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expire_boundary_and_now_semantics() {
        let now_opt = PruneExpire {
            raw: "now".into(),
            secs: 0,
        };
        assert!(!is_too_recent(1000, 1000, &now_opt));
        assert!(!is_too_recent(1005, 1000, &now_opt));

        let week = PruneExpire::default();
        let t = 1_700_000_000;
        assert!(is_too_recent(t - 604_799, t, &week));
        assert!(!is_too_recent(t - 604_800, t, &week));
        assert!(!is_too_recent(t - 700_000, t, &week));
    }
}
