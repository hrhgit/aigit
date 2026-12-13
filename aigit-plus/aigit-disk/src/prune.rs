//! `aigit disk prune`：回收做完、内容已全在主干里的整个工作目录（只手动，保留分支）。

use crate::config::{Config, PruneExpire};
use crate::inuse::{self, REASON_CWD, REASON_HELD, REASON_WORKTREE, Verdict};
use crate::measure;
use crate::prune_ignored::{IgnoredOk, check_ignored_and_caches};
use crate::prune_report::{
    PruneDirEntry, PruneOutcome, PruneReport, REASON_DIRTY, REASON_GENERATED_UNPROVEN,
    REASON_LOCKED, REASON_MAIN, REASON_NOT_IN_TRUNK, REASON_OPEN_CHANGE, format_prune_message,
};
use crate::prune_stage;
use crate::remove;
use crate::trunk;
use crate::{Repo, Result, err, format_age, now};
use aigit_plugin_kit::fsutil::{self, DirMap, normalize_path};
use aigit_plugin_kit::git::WorktreeInfo;
use aigit_plugin_kit::platform::{self, ProcessTable};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// `aigit disk prune` 的运行选项。
#[derive(Debug, Clone)]
pub struct PruneOptions {
    pub dry_run: bool,
    pub expire: PruneExpire,
    /// 非空时只检查这些指定的工作目录；为空时看全部工作目录。
    pub filter_dirs: Vec<PathBuf>,
    /// 本次命令的启动目录（用于识别当前命令是否就站在这个工作目录里）。
    pub start: PathBuf,
}

enum EvalResult {
    Eligible {
        ignored: IgnoredOk,
        written: i64,
        freed: u64,
    },
    Keep(PruneDirEntry),
}

struct LivePruneState {
    procs: Option<Option<ProcessTable>>,
    ignored_pids: HashSet<u32>,
    changes: Option<DirMap<Option<String>>>,
}

impl LivePruneState {
    fn new() -> Self {
        let mut ignored_pids = HashSet::new();
        ignored_pids.insert(std::process::id());
        Self {
            procs: None,
            ignored_pids,
            changes: None,
        }
    }

    fn invalidate(&mut self) {
        self.procs = None;
        self.changes = None;
    }

    fn procs(&mut self) -> Option<&ProcessTable> {
        if self.procs.is_none() {
            self.procs = Some(platform::list_processes());
        }
        self.procs.as_ref().and_then(Option::as_ref)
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
    let has_procs = platform::supports_process_table();
    if !has_procs && opts.expire.is_now() {
        return err(
            "unsupported",
            "这个系统上看不到进程，无法判断此刻有没有人在用，不支持 --expire now",
        );
    }

    let _lock = if opts.dry_run {
        None
    } else {
        match fsutil::try_lock_exclusive(&repo.lock_path())? {
            Some(l) => Some(l),
            None => return Ok(PruneOutcome::Busy),
        }
    };

    if !opts.dry_run {
        remove::empty_trash(&repo.trash_dir());
    }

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

    let mut live = LivePruneState::new();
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
            &mut live,
        )?;
        if entry.verdict == "prune" {
            total_freed = total_freed.saturating_add(entry.freed);
        }
        entries.push(entry);
    }

    let mut notes = Vec::new();
    let skipped_procs = live
        .procs
        .as_ref()
        .and_then(Option::as_ref)
        .map(|t| t.skipped);
    if let Some(n) = skipped_procs
        && n > 0
    {
        notes.push(crate::du::format_skipped_procs_note(n));
    }

    Ok(PruneOutcome::Done(PruneReport {
        dry_run: opts.dry_run,
        expire: opts.expire.raw.clone(),
        no_procs_notice: !has_procs,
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
    for d in raw_dirs {
        let Some(matched) = existing_wts.iter().find(|wt| fsutil::same_dir(&wt.path, d)) else {
            return err("no_dir", format!("{} 不是本仓库的工作目录", d.display()));
        };
        if !out
            .iter()
            .any(|prev| fsutil::same_dir(&prev.path, &matched.path))
        {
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
    live: &mut LivePruneState,
) -> Result<PruneDirEntry> {
    let branch = short_branch(wt.branch.as_deref());
    let dir_str = wt.path.to_string_lossy().into_owned();
    let (ignored, written, freed) = match evaluate_worktree(
        repo,
        cfg,
        opts,
        wt,
        branch.as_deref(),
        all_wt_norms,
        main_commit,
        start_norm,
        live,
    )? {
        EvalResult::Eligible {
            ignored,
            written,
            freed,
        } => (ignored, written, freed),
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

    // 真实动手前当场复核易变状态（改动、占位、进程、工作区干净），避免前面删除耗时引入竞态。
    if let Some(keep) = recheck_live_before_remove(repo, wt, branch.as_deref(), start_norm, live)? {
        return Ok(keep);
    }
    let removed = remove_worktree(repo, cfg, wt, &branch, all_wt_norms, ignored)?;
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

/// 动手删一个已判定可删的工作目录：有依据的生成物先挪到可恢复位置并再核一次摘要，
/// 再用同一套判断重扫被忽略文件；缓存改名进 trash 再删，最后 `git worktree remove`（不加 --force）。
/// 任一步不成就把生成物挪回并给出保留或失败记录。
fn remove_worktree(
    repo: &Repo,
    cfg: &Config,
    wt: &WorktreeInfo,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
    ignored: IgnoredOk,
) -> Result<std::result::Result<(), PruneDirEntry>> {
    let dir_str = wt.path.to_string_lossy().into_owned();
    let staged = match prune_stage::stage(&repo.trash_dir(), &ignored.generated.proven) {
        Ok(s) => s,
        Err(msg) => {
            let keep =
                PruneDirEntry::keep(&dir_str, branch.clone(), REASON_GENERATED_UNPROVEN, msg);
            return Ok(Err(keep));
        }
    };
    let rescan = match check_ignored_and_caches(wt, cfg, &dir_str, branch, all_wt_norms) {
        Ok(Ok(rescan)) => rescan,
        Ok(Err(keep)) => return Ok(Err(with_restore(keep, staged))),
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    };
    for cache in &rescan.scan.caches {
        if let Err(e) = remove::remove_cache(&cache.path, &repo.trash_dir()) {
            let msg = format!("清理缓存 {} 失败：{e}", cache.path.display());
            let failed = PruneDirEntry::failed(&dir_str, branch.clone(), None, msg);
            return Ok(Err(with_restore(failed, staged)));
        }
    }
    let rm_out = match repo.run(&["worktree", "remove", "--", &dir_str]) {
        Ok(out) => out,
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    };
    if rm_out.code != 0 {
        let detail = rm_out.stderr.trim();
        let msg = if detail.is_empty() {
            format!("git worktree remove 拒绝（退出码 {}）", rm_out.code)
        } else {
            format!("git worktree remove 拒绝：{detail}")
        };
        let failed = PruneDirEntry::failed(&dir_str, branch.clone(), None, msg);
        return Ok(Err(with_restore(failed, staged)));
    }
    staged.discard();
    Ok(Ok(()))
}

/// 把挪走的生成物放回原处；放不回的（原处已有新文件）在说明里写出暂存路径。
fn with_restore(mut entry: PruneDirEntry, staged: prune_stage::Staged) -> PruneDirEntry {
    let left = staged.restore();
    if !left.is_empty() {
        let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
        entry.message = format!(
            "{}；生成物原处已有新文件，留在 {}",
            entry.message,
            list.join("、")
        );
    }
    entry
}

fn restore_quietly(staged: prune_stage::Staged) {
    let _ = staged.restore();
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
) -> Result<EvalResult> {
    let dir_str = wt.path.to_string_lossy().into_owned();
    let branch_owned = branch.map(str::to_string);

    // 条件 1：不是主检出，没被锁住，里面也不包含其它工作目录。
    if let Some(keep) = check_static_guards(wt, &dir_str, &branch_owned, all_wt_norms) {
        return Ok(EvalResult::Keep(keep));
    }
    // 条件 2：没有开着的改动、没被 hold 占着、没有进程在里面。
    if let Some(keep) = check_active_signals(repo, wt, branch, start_norm, live)? {
        return Ok(EvalResult::Keep(keep));
    }
    // 条件 3：工作区干净。
    if !trunk::is_worktree_clean(&wt.path)? {
        return Ok(EvalResult::Keep(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_DIRTY,
            "工作区不干净，有未提交修改或未跟踪文件",
        )));
    }
    // 条件 4：内容全在主干里（与 du 共用同一判断）。
    if !trunk::is_content_in_trunk(repo, &wt.path, main_commit)? {
        let msg = if main_commit.is_none() {
            "仓库尚未建立主干（refs/aigit/main），无法确认内容已进主干"
        } else {
            "目录里有尚未进入主干的提交或内容"
        };
        return Ok(EvalResult::Keep(PruneDirEntry::keep(
            dir_str,
            branch_owned,
            REASON_NOT_IN_TRUNK,
            msg,
        )));
    }
    // 条件 5：被忽略文件只能是可清缓存或生成物。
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

    let freed = measure::measure_path_excluding(&wt.path, &[]).bytes;
    Ok(EvalResult::Eligible {
        ignored,
        written,
        freed,
    })
}

fn check_static_guards(
    wt: &WorktreeInfo,
    dir_str: &str,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
) -> Option<PruneDirEntry> {
    if wt.is_main {
        return Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_MAIN,
            "主检出目录不能删除",
        ));
    }
    if wt.locked {
        let msg = match &wt.lock_reason {
            Some(r) => format!("已被 git worktree lock 锁住（{r}）"),
            None => "已被 git worktree lock 锁住".into(),
        };
        return Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_LOCKED,
            msg,
        ));
    }
    let wt_norm = normalize_path(&wt.path);
    if all_wt_norms
        .iter()
        .any(|other| other != &wt_norm && other.starts_with(&wt_norm))
    {
        return Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_WORKTREE,
            "里面包含本仓库的另一个工作目录，不动",
        ));
    }
    None
}

fn check_active_signals(
    repo: &Repo,
    wt: &WorktreeInfo,
    branch: Option<&str>,
    start_norm: &Path,
    live: &mut LivePruneState,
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

    let now_secs = now();
    let ignored_pids = live.ignored_pids.clone();
    if let Some(table) = live.procs()
        && let Some(Verdict::Keep { reason, pids }) =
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
    Ok(None)
}

fn recheck_live_before_remove(
    repo: &Repo,
    wt: &WorktreeInfo,
    branch: Option<&str>,
    start_norm: &Path,
    live: &mut LivePruneState,
) -> Result<Option<PruneDirEntry>> {
    live.invalidate();
    if let Some(entry) = check_active_signals(repo, wt, branch, start_norm, live)? {
        return Ok(Some(entry));
    }
    if !trunk::is_worktree_clean(&wt.path)? {
        return Ok(Some(PruneDirEntry::keep(
            wt.path.to_string_lossy(),
            branch.map(str::to_string),
            REASON_DIRTY,
            "工作区不干净，有未提交修改或未跟踪文件",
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
