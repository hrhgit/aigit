//! 什么算有人在用：统一的“清 / 留”判断函数与 `aigit hold --list` 查询。

use crate::find::{CacheCandidate, CacheProtection, CacheWhy};
use crate::measure::MeasuredCache;
use crate::{Error, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::fsutil::normalize_path;
use aigit_plugin_kit::platform::ProcessTable;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const REASON_LOCKED: &str = "locked";
pub const REASON_CHANGED: &str = "changed";
pub const REASON_PRIVATE: &str = "private";
pub const REASON_DECLARATION: &str = "declaration_error";
pub const REASON_RECENT: &str = "recent";
pub const REASON_SHARED: &str = "shared";
pub const REASON_HELD: &str = "held";
pub const REASON_OPEN: &str = "open";
pub const REASON_CWD: &str = "cwd";
pub const REASON_LINK: &str = "link";
pub const REASON_MOUNT: &str = "mount";
pub const REASON_WORKTREE: &str = "worktree";
pub const REASON_NO_PROCS: &str = "no_procs";

/// 一块缓存的清理结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Clean,
    Keep {
        reason: &'static str,
        pids: Vec<u32>,
    },
}

impl Verdict {
    pub fn keep(reason: &'static str) -> Self {
        Self::Keep {
            reason,
            pids: Vec::new(),
        }
    }

    pub fn is_clean(&self) -> bool {
        matches!(self, Self::Clean)
    }

    pub fn verdict_str(&self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Keep { .. } => "keep",
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Clean => None,
            Self::Keep { reason, .. } => Some(reason),
        }
    }

    pub fn pids(&self) -> &[u32] {
        match self {
            Self::Clean => &[],
            Self::Keep { pids, .. } => pids.as_slice(),
        }
    }
}

/// 算出当前进程自己及其全部各级父进程 PID 集合，进程占用判断会排除它们。
pub fn ancestor_pids(table: &ProcessTable, self_pid: u32) -> HashSet<u32> {
    let ppid_map: HashMap<u32, u32> = table.procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut ignored = HashSet::new();
    let mut cur = self_pid;
    while cur != 0 && ignored.insert(cur) {
        match ppid_map.get(&cur) {
            Some(&parent) => cur = parent,
            None => break,
        }
    }
    ignored
}

/// 统一判断一块缓存是“清”还是“留”以及原因。当前进程表用实际打开/执行路径判断占用。
///
/// - `tight_or_now`：此刻空间紧（文件系统低于 `minFree` 或缓存合计超过 `maxSize`）或者 `--now`。
/// - `allow_no_procs`：手动 `clean`（不含 `--now`）在问不出进程的系统上允许只用第 1、2 条。
#[allow(clippy::too_many_arguments)]
pub fn decide(
    cache: &MeasuredCache,
    procs: Option<&ProcessTable>,
    ignored_pids: &HashSet<u32>,
    held: bool,
    tight_or_now: bool,
    allow_no_procs: bool,
    idle_secs: u64,
    now_secs: i64,
) -> Verdict {
    if let Some(reason) = protection_reason(&cache.candidate) {
        return Verdict::keep(reason);
    }
    if cache.candidate.is_symlink {
        return Verdict::Keep {
            reason: REASON_LINK,
            pids: Vec::new(),
        };
    }
    if cache.has_mount {
        return Verdict::Keep {
            reason: REASON_MOUNT,
            pids: Vec::new(),
        };
    }
    if cache.candidate.has_worktree {
        return Verdict::Keep {
            reason: REASON_WORKTREE,
            pids: Vec::new(),
        };
    }
    if held {
        return Verdict::Keep {
            reason: REASON_HELD,
            pids: Vec::new(),
        };
    }

    let retained = normal_retention(cache, idle_secs, now_secs);
    let shared = cache.candidate.why == CacheWhy::SharedTag;
    if !tight_or_now && shared {
        return Verdict::keep(REASON_SHARED);
    }
    match procs {
        Some(table) => {
            if let Some(verdict) = check_cache_processes(&cache.candidate.path, table, ignored_pids)
            {
                return verdict;
            }
        }
        None => {
            if !allow_no_procs || idle_secs == 0 || shared {
                return Verdict::Keep {
                    reason: REASON_NO_PROCS,
                    pids: Vec::new(),
                };
            }
        }
    }

    match retained {
        Some(reason) if !tight_or_now || procs.is_none() => Verdict::keep(reason),
        _ => Verdict::Clean,
    }
}

/// 平时留着的块，只有空间紧或 --now 才能进入删除流程。
pub(crate) fn normal_retention(
    cache: &MeasuredCache,
    idle_secs: u64,
    now_secs: i64,
) -> Option<&'static str> {
    if cache.candidate.why == CacheWhy::SharedTag {
        return Some(REASON_SHARED);
    }
    let idle = i64::try_from(idle_secs).unwrap_or(i64::MAX);
    (now_secs.saturating_sub(cache.written) < idle).then_some(REASON_RECENT)
}

pub(crate) fn protection_reason(cache: &CacheCandidate) -> Option<&'static str> {
    match (&cache.protection, cache.locked) {
        (_, true) => Some(REASON_LOCKED),
        (Some(CacheProtection::Private(_)), _) => Some(REASON_PRIVATE),
        (Some(CacheProtection::DeclarationError), _) => Some(REASON_DECLARATION),
        (Some(CacheProtection::Changed), _) => Some(REASON_CHANGED),
        _ => None,
    }
}

/// 检查工作目录是否被进程占着，供 `prune` 删除整个工作目录时使用。
///
/// 缓存清理只用 [`check_cache_processes`]，终端停在工作目录里不妨碍清掉无人使用的缓存。
pub fn check_dir_processes(
    target_dir: &Path,
    scope_dir: &Path,
    table: &ProcessTable,
    ignored_pids: &HashSet<u32>,
    max_cwd_age: Option<u64>,
    now_secs: i64,
) -> Option<Verdict> {
    if let Some(verdict) = check_process_files(target_dir, table, ignored_pids, true) {
        return Some(verdict);
    }

    let scope_norm = normalize_path(scope_dir);
    let max_age_i64 = max_cwd_age.map(|s| i64::try_from(s).unwrap_or(i64::MAX));
    let mut cwd_pids = Vec::new();
    for p in &table.procs {
        if ignored_pids.contains(&p.pid) {
            continue;
        }
        let age_ok = match max_age_i64 {
            Some(limit) => now_secs.saturating_sub(p.start_time) < limit,
            None => true,
        };
        if age_ok && p.cwd.as_deref().is_some_and(|c| c.starts_with(&scope_norm)) {
            cwd_pids.push(p.pid);
        }
    }
    if !cwd_pids.is_empty() {
        cwd_pids.sort_unstable();
        cwd_pids.dedup();
        return Some(Verdict::Keep {
            reason: REASON_CWD,
            pids: cwd_pids,
        });
    }
    None
}

/// 只看缓存中的打开文件/映射文件和正在执行的程序；目录里恰好有一个终端不算缓存占用。
pub fn check_cache_processes(
    target_dir: &Path,
    table: &ProcessTable,
    ignored_pids: &HashSet<u32>,
) -> Option<Verdict> {
    check_process_files(target_dir, table, ignored_pids, false)
}

fn check_process_files(
    target_dir: &Path,
    table: &ProcessTable,
    ignored_pids: &HashSet<u32>,
    whole_worktree: bool,
) -> Option<Verdict> {
    let target_norm = normalize_path(target_dir);
    let mut open_pids = Vec::new();
    for p in &table.procs {
        if ignored_pids.contains(&p.pid) {
            continue;
        }
        let in_target = |path: &Path| path.starts_with(&target_norm);
        let occupied = if whole_worktree {
            p.exe
                .iter()
                .chain(&p.open_files)
                .any(|path| in_target(path))
        } else {
            p.files_in_use().any(in_target)
        };
        if occupied {
            open_pids.push(p.pid);
        }
    }
    if !open_pids.is_empty() {
        open_pids.sort_unstable();
        open_pids.dedup();
        return Some(Verdict::Keep {
            reason: REASON_OPEN,
            pids: open_pids,
        });
    }
    None
}

/// 询问一个工作目录是否正被 `aigit hold` 占着。
pub fn is_worktree_held(worktree: &Path) -> Result<bool> {
    let mut cmd = aigit::command(worktree);
    cmd.args(["hold", "--list", "--json"]);
    let out = aigit::output_result(&mut cmd, None)?;
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if out.code == 0 && val["ok"] == true {
        return Ok(val["held"].as_bool().unwrap_or(false));
    }
    let msg = val["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| out.stderr.trim().to_string());
    Err(Error::new(
        "aigit",
        format!(
            "查询工作目录 {} 的占位失败：{}",
            worktree.display(),
            if msg.is_empty() {
                "退出码非 0"
            } else {
                &msg
            }
        ),
    ))
}

/// 给人看的不清原因中文说明。
pub fn describe_reason(reason: Option<&str>, pids: &[u32]) -> String {
    let fmt_pids = || -> String {
        if pids.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = pids.iter().map(u32::to_string).collect();
            format!("（pid {}）", list.join("、"))
        }
    };
    match reason {
        None => "可清".into(),
        Some(REASON_LOCKED) => "工作目录被 Git 锁定".into(),
        Some(REASON_CHANGED) => "扫描后有变化或无法复核".into(),
        Some(REASON_PRIVATE) => "含声明为私密的文件".into(),
        Some(REASON_DECLARATION) => "无法核对文件分类声明".into(),
        Some(REASON_RECENT) => "刚被写过".into(),
        Some(REASON_SHARED) => "中心共用缓存，空间足够".into(),
        Some(REASON_HELD) => "目录被 aigit hold 占着".into(),
        Some(REASON_OPEN) => format!("有进程正打开里面的文件{}", fmt_pids()),
        Some(REASON_CWD) => format!("有刚启动的进程在目录里{}", fmt_pids()),
        Some(REASON_LINK) => "缓存根是软链接，不动".into(),
        Some(REASON_MOUNT) => "里面挂着别的文件系统，不动".into(),
        Some(REASON_WORKTREE) => "里面有工作目录，不动".into(),
        Some(REASON_NO_PROCS) => "进程信息不完整，不能确认安全".into(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
#[path = "inuse_tests.rs"]
mod tests;
