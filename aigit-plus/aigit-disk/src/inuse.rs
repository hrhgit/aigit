//! 什么算有人在用：统一的“清 / 留”判断函数与 `aigit hold --list` 查询。

use crate::measure::MeasuredCache;
use crate::{Error, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::fsutil::normalize_path;
use aigit_plugin_kit::platform::ProcessTable;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const REASON_RECENT: &str = "recent";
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

    match procs {
        Some(table) => {
            if let Some(verdict) = check_cache_processes(&cache.candidate.path, table, ignored_pids)
            {
                return verdict;
            }
        }
        None => {
            if !allow_no_procs || idle_secs == 0 {
                return Verdict::Keep {
                    reason: REASON_NO_PROCS,
                    pids: Vec::new(),
                };
            }
        }
    }

    let idle_i64 = i64::try_from(idle_secs).unwrap_or(i64::MAX);
    let recent = now_secs.saturating_sub(cache.written) < idle_i64;
    if !recent {
        return Verdict::Clean;
    }
    if tight_or_now && procs.is_some() {
        return Verdict::Clean;
    }
    Verdict::Keep {
        reason: REASON_RECENT,
        pids: Vec::new(),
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
    if let Some(verdict) = check_cache_processes(target_dir, table, ignored_pids) {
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
    let target_norm = normalize_path(target_dir);
    let mut open_pids = Vec::new();
    for p in &table.procs {
        if ignored_pids.contains(&p.pid) {
            continue;
        }
        let exe_in = p
            .exe
            .as_deref()
            .is_some_and(|e| e.starts_with(&target_norm));
        let file_in = p.open_files.iter().any(|f| f.starts_with(&target_norm));
        if exe_in || file_in {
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
        Some(REASON_RECENT) => "刚被写过".into(),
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
mod tests {
    use super::*;
    use crate::find::{CacheCandidate, CacheScope, CacheWhy};
    use aigit_plugin_kit::platform::ProcessInfo;
    use std::path::PathBuf;

    fn sample_cache(written: i64, is_symlink: bool, has_mount: bool) -> MeasuredCache {
        MeasuredCache {
            candidate: CacheCandidate {
                path: PathBuf::from("/wt/a/target"),
                why: CacheWhy::Tag,
                scope: CacheScope::Worktree(PathBuf::from("/wt/a")),
                is_symlink,
                has_worktree: false,
            },
            bytes: 4096,
            files: 1,
            written,
            has_mount,
        }
    }

    fn empty_table() -> ProcessTable {
        ProcessTable {
            procs: Vec::new(),
            skipped: 0,
        }
    }

    #[test]
    fn rules_priority_and_tight_override_recent() {
        let now = 100_000;
        let idle = 10_800;
        let table = empty_table();
        let ignored = HashSet::new();

        // 1. 软链接和跨挂载点最高优先，连 tight/--now 也不动。
        let link = sample_cache(0, true, false);
        assert_eq!(
            decide(&link, Some(&table), &ignored, false, true, false, idle, now),
            Verdict::Keep {
                reason: REASON_LINK,
                pids: vec![]
            }
        );
        let mount = sample_cache(0, false, true);
        assert_eq!(
            decide(
                &mount,
                Some(&table),
                &ignored,
                false,
                true,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_MOUNT,
                pids: vec![]
            }
        );

        // 2. held 挡住，连 tight 也不动。
        let old = sample_cache(now - 20_000, false, false);
        assert_eq!(
            decide(&old, Some(&table), &ignored, true, true, false, idle, now),
            Verdict::Keep {
                reason: REASON_HELD,
                pids: vec![]
            }
        );

        // 3. 刚写过：平时留（recent），空间紧或 --now 时清。
        let recent = sample_cache(now - 60, false, false);
        assert_eq!(
            decide(
                &recent,
                Some(&table),
                &ignored,
                false,
                false,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_RECENT,
                pids: vec![]
            }
        );
        assert_eq!(
            decide(
                &recent,
                Some(&table),
                &ignored,
                false,
                true,
                false,
                idle,
                now
            ),
            Verdict::Clean
        );

        // 4. 超过 idle：平时也清。
        assert_eq!(
            decide(&old, Some(&table), &ignored, false, false, false, idle, now),
            Verdict::Clean
        );
    }

    #[test]
    fn worktree_blocks_even_when_tight_and_sits_between_mount_and_held() {
        let now = 100_000;
        let idle = 10_800;
        let table = empty_table();
        let ignored = HashSet::new();

        // 里面有工作目录：排在 link/mount 之后、held 之前，tight/--now 都挡得住。
        let mut wt_cache = sample_cache(0, false, false);
        wt_cache.candidate.has_worktree = true;
        assert_eq!(
            decide(
                &wt_cache,
                Some(&table),
                &ignored,
                true,
                true,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_WORKTREE,
                pids: vec![]
            }
        );
        assert_eq!(
            describe_reason(Some(REASON_WORKTREE), &[]),
            "里面有工作目录，不动"
        );

        let mut link_and_wt = sample_cache(0, true, false);
        link_and_wt.candidate.has_worktree = true;
        assert_eq!(
            decide(
                &link_and_wt,
                Some(&table),
                &ignored,
                false,
                true,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_LINK,
                pids: vec![]
            }
        );

        let mut mount_and_wt = sample_cache(0, false, true);
        mount_and_wt.candidate.has_worktree = true;
        assert_eq!(
            decide(
                &mount_and_wt,
                Some(&table),
                &ignored,
                false,
                true,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_MOUNT,
                pids: vec![]
            }
        );
    }

    #[test]
    fn cache_use_requires_an_open_file_or_executable_path() {
        let now = 100_000;
        let idle = 10_800;
        let old = sample_cache(now - 20_000, false, false);

        let table = ProcessTable {
            procs: vec![
                ProcessInfo {
                    pid: 10,
                    ppid: 1,
                    start_time: now - 5,
                    exe: Some(PathBuf::from("/usr/bin/bash")),
                    cwd: Some(PathBuf::from("/wt/a")),
                    open_files: vec![],
                },
                ProcessInfo {
                    pid: 20,
                    ppid: 10,
                    start_time: now - 1,
                    exe: Some(PathBuf::from("/usr/bin/aigit-disk")),
                    cwd: Some(PathBuf::from("/wt/a")),
                    open_files: vec![],
                },
                ProcessInfo {
                    pid: 30,
                    ppid: 1,
                    start_time: now - 50_000, // 超过 idle 启动的老进程
                    exe: Some(PathBuf::from("/usr/bin/zsh")),
                    cwd: Some(PathBuf::from("/wt/a")),
                    open_files: vec![],
                },
            ],
            skipped: 0,
        };
        let ignored = ancestor_pids(&table, 20);
        assert!(ignored.contains(&20) && ignored.contains(&10));
        // 自己和父进程（10, 20）不算，老进程（30）启动超过 idle 也不算 cwd -> 可清！
        assert_eq!(
            decide(&old, Some(&table), &ignored, false, false, false, idle, now),
            Verdict::Clean
        );

        // 进程只停在工作目录里，没有打开缓存内容 -> 不挡缓存清理。
        let mut table2 = table.clone();
        table2.procs.push(ProcessInfo {
            pid: 40,
            ppid: 1,
            start_time: now - 10,
            exe: Some(PathBuf::from("/usr/bin/sleep")),
            cwd: Some(PathBuf::from("/wt/a/src")),
            open_files: vec![],
        });
        assert_eq!(
            decide(&old, Some(&table2), &ignored, false, true, false, idle, now),
            Verdict::Clean
        );

        // 即使是老进程，只要开着缓存里的文件 -> open 挡住（且优先于 cwd）。
        let mut table3 = table2.clone();
        table3.procs[2]
            .open_files
            .push(PathBuf::from("/wt/a/target/debug/app"));
        assert_eq!(
            decide(&old, Some(&table3), &ignored, false, true, false, idle, now),
            Verdict::Keep {
                reason: REASON_OPEN,
                pids: vec![30]
            }
        );

        // 执行路径在缓存里同样算占用。
        let mut table4 = table2;
        table4.procs[3].exe = Some(PathBuf::from("/wt/a/target/debug/app"));
        assert_eq!(
            decide(
                &old,
                Some(&table4),
                &ignored,
                false,
                false,
                false,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_OPEN,
                pids: vec![40]
            }
        );
    }

    #[test]
    fn no_procs_mode_behaves_per_spec() {
        let now = 100_000;
        let idle = 10_800;
        let ignored = HashSet::new();
        let old = sample_cache(now - 20_000, false, false);
        let recent = sample_cache(now - 60, false, false);

        // 自动/du 模式（allow_no_procs = false）：报 no_procs。
        assert_eq!(
            decide(&old, None, &ignored, false, false, false, idle, now),
            Verdict::Keep {
                reason: REASON_NO_PROCS,
                pids: vec![]
            }
        );
        // 手动 clean 模式（allow_no_procs = true）：老的可清，新的即便 tight 也留。
        assert_eq!(
            decide(&old, None, &ignored, false, false, true, idle, now),
            Verdict::Clean
        );
        assert_eq!(
            decide(&recent, None, &ignored, false, true, true, idle, now),
            Verdict::Keep {
                reason: REASON_RECENT,
                pids: vec![]
            }
        );

        let partial = ProcessTable {
            procs: Vec::new(),
            skipped: 1,
        };
        assert_eq!(
            decide(
                &old,
                Some(&partial),
                &ignored,
                false,
                false,
                true,
                idle,
                now
            ),
            Verdict::Clean
        );
        let partial_with_visible_use = ProcessTable {
            procs: vec![ProcessInfo {
                pid: 7,
                ppid: 1,
                start_time: now,
                exe: None,
                cwd: None,
                open_files: vec![PathBuf::from("/wt/a/target/debug/app")],
            }],
            skipped: 1,
        };
        assert_eq!(
            decide(
                &old,
                Some(&partial_with_visible_use),
                &ignored,
                false,
                false,
                true,
                idle,
                now
            ),
            Verdict::Keep {
                reason: REASON_OPEN,
                pids: vec![7]
            }
        );

        // Without a process table at all, zero idle cannot prove a cache is unused.
        assert_eq!(
            decide(&old, None, &ignored, false, false, true, 0, now),
            Verdict::Keep {
                reason: REASON_NO_PROCS,
                pids: vec![]
            }
        );
    }
}
