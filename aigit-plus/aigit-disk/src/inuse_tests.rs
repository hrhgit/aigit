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
            locked: false,
            protection: None,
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
fn shared_cache_still_protects_open_files_under_pressure() {
    let mut cache = sample_cache(0, false, false);
    cache.candidate.why = CacheWhy::SharedTag;
    cache.candidate.scope = CacheScope::Center {
        owner: "test".into(),
        owner_dir: PathBuf::from("/center/test"),
    };
    cache.candidate.path = PathBuf::from("/center/test/cache");
    assert_eq!(
        decide(&cache, None, &HashSet::new(), false, true, true, 1, 100),
        Verdict::keep(REASON_NO_PROCS)
    );
    let mut table = empty_table();
    table.procs.push(ProcessInfo {
        pid: 7,
        ppid: 1,
        start_time: 0,
        exe: None,
        cwd: None,
        open_files: vec![cache.candidate.path.join("artifact")],
        exe_unlinked: false,
        live_open_files: None,
    });
    assert_eq!(
        decide(
            &cache,
            Some(&table),
            &HashSet::new(),
            false,
            true,
            false,
            0,
            100
        ),
        Verdict::Keep {
            reason: REASON_OPEN,
            pids: vec![7]
        }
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
                exe_unlinked: false,
                live_open_files: None,
            },
            ProcessInfo {
                pid: 20,
                ppid: 10,
                start_time: now - 1,
                exe: Some(PathBuf::from("/usr/bin/aigit-disk")),
                cwd: Some(PathBuf::from("/wt/a")),
                open_files: vec![],
                exe_unlinked: false,
                live_open_files: None,
            },
            ProcessInfo {
                pid: 30,
                ppid: 1,
                start_time: now - 50_000, // 超过 idle 启动的老进程
                exe: Some(PathBuf::from("/usr/bin/zsh")),
                cwd: Some(PathBuf::from("/wt/a")),
                open_files: vec![],
                exe_unlinked: false,
                live_open_files: None,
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
        exe_unlinked: false,
        live_open_files: None,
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
            exe_unlinked: false,
            live_open_files: None,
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
