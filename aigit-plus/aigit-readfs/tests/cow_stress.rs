//! 写时复制重度测试（`AIGIT_TEST_LONG=1` 才跑，见 `docs/core/testing.md`）：
//! - 多个写时复制目录同时跟一串主干落地并交错清理旧下层；
//! - 中途杀掉 `cow follow` 进程以及强杀 `cow mount` 守护进程后恢复；
//! - 反复挂卸（正常卸载、`SIGTERM`、`SIGKILL`）叠加后台并发 `cow prune --expire 0`。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::lower;
use common::{
    CowDir, DaemonGuard, MountCleanup, Scratch, aigit, cow_connect, cow_unmount, expensive,
    fuse_or_skip, git, git_env as env, mounted, mounts_under, readfs, run_prune, send_sig,
    wait_until,
};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn read(p: PathBuf) -> String {
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读 {} 失败：{e}", p.display()))
}

fn make_repo(lab: &Scratch) -> PathBuf {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    for i in 0..16 {
        lab.write(
            &format!("repo/dir{}/shared_{i}.txt", i % 4),
            &format!("init-{i}\n"),
        );
    }
    lab.write("repo/w1_edit.txt", "orig-w1\n");
    lab.write("repo/w2_del.txt", "del-w2\n");
    lab.write("repo/w3_src.txt", "mv-w3\n");
    lab.write("repo/del_me.txt", "del-me\n");
    git(lab, &repo, &["add", "-A"]);
    git(lab, &repo, &["commit", "-q", "-m", "init"]);
    aigit(lab, &repo, &["init"]);
    repo
}

/// 按工作目录路径重挂并返回带 `stdout` 保持存活的 `DaemonGuard`（避免退出写末行时 BrokenPipe）。
fn spawn_remount_by_path(lab: &Scratch, repo: &Path, path: &Path) -> (DaemonGuard, u32) {
    let mut cmd = readfs();
    cmd.current_dir(repo)
        .args(["cow", "mount"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = env(lab, &mut cmd).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    assert!(
        reader.read_line(&mut line).unwrap() > 0,
        "cow mount 提前退出"
    );
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let pid = ready["pid"].as_u64().unwrap() as u32;
    let mp = PathBuf::from(ready["mountpoint"].as_str().unwrap());
    (
        DaemonGuard {
            child: Some(child),
            stdout: Some(reader),
            mp,
        },
        pid,
    )
}

fn store_commit_dirs(store: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(store)
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".locks")
        .collect();
    out.sort();
    out
}

fn assert_shared_files_match_main(
    lab: &Scratch,
    repo: &Path,
    wt: &Path,
    main: &str,
    skip: &[&str],
) {
    for rel in git(lab, repo, &["ls-tree", "-r", "--name-only", main]).lines() {
        if rel.is_empty() || skip.contains(&rel) {
            continue;
        }
        let expected = git(lab, repo, &["show", &format!("{main}:{rel}")]);
        let actual = read(wt.join(rel));
        assert_eq!(
            actual.trim_end_matches('\n'),
            expected.trim_end_matches('\n'),
            "{}/{rel} 与主干 {main} 不一致",
            wt.display()
        );
    }
}

fn install_kill_follow_wrapper(lab: &Scratch, wt: &Path) -> PathBuf {
    let orig_cmd = git(lab, wt, &["config", "--get", "aigit.followCommand"]);
    let counter = lab.path("follow-attempts.txt");
    let done_counter = lab.path("follow-done.txt");
    let pause_dir = lab.path("pause-follow");
    let wrapper = lab.path("kill-follow.sh");
    let script = format!(
        r#"#!/bin/sh
n=0
[ -f '{counter}' ] && n=$(cat '{counter}')
n=$((n + 1))
printf '%s\n' "$n" > '{counter}'
if [ "$n" -le 2 ]; then
    pdir='{pause_dir}-'"$n"
    rm -rf "$pdir"
    tmp=$(mktemp)
    cat > "$tmp"
    AIGIT_READFS_TEST_PAUSE="lower_build_before_rename:$pdir" setsid sh -c "exec $1" < "$tmp" &
    pid=$!
    i=0
    while [ ! -f "$pdir/reached" ] && [ "$i" -lt 400 ]; do
        sleep 0.01
        i=$((i + 1))
    done
    kill -9 -"$pid" 2>/dev/null || kill -9 "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    rm -f "$tmp"
    printf '%s\n' "$n" > '{done_counter}'
    exit 137
fi
sh -c "exec $1"
rc=$?
printf '%s\n' "$n" > '{done_counter}'
exit $rc
"#,
        counter = counter.display(),
        done_counter = done_counter.display(),
        pause_dir = pause_dir.display(),
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wrapped = format!(
        "'{}' '{}'",
        wrapper.display(),
        orig_cmd.replace('\'', r"'\''")
    );
    git(
        lab,
        wt,
        &["config", "--worktree", "aigit.followCommand", &wrapped],
    );
    done_counter
}

fn stop_target_round(
    lab: &Scratch,
    target: &CowDir,
    pid: u32,
    guard_slot: &mut Option<DaemonGuard>,
    round: usize,
) {
    match round % 3 {
        0 => {
            cow_unmount(lab, &target.layer);
            if let Some(mut g) = guard_slot.take()
                && let Some(mut c) = g.child.take()
            {
                let _ = c.wait();
            }
        }
        1 => {
            send_sig(pid, "-TERM");
            if let Some(mut g) = guard_slot.take()
                && let Some(mut c) = g.child.take()
            {
                let _ = c.wait();
            }
            assert!(
                aigit_readfs::wait_unmounted(
                    &target.layer,
                    Some(&target.path),
                    Duration::from_secs(10)
                )
                .unwrap()
            );
        }
        _ => {
            send_sig(pid, "-9");
            if let Some(mut g) = guard_slot.take() {
                if let Some(mut c) = g.child.take() {
                    let _ = c.wait();
                }
                // 故意留着断连挂载点测后续 `clean_mountpoint` 或直接重挂自愈（外层已有 `MountCleanup` 兜底）。
                g.disarm_mount_cleanup();
            }
            wait_until("dead after kill", Duration::from_secs(5), || {
                std::fs::read_dir(&target.path).is_err()
            });
            if round % 2 == 1 {
                let _ = aigit_readfs::clean_mountpoint(&target.path);
                assert!(!mounted(&target.path), "round {round}: 应已卸载");
            }
        }
    }
    if round % 3 != 2 {
        assert!(!mounted(&target.path), "round {round}: 应已卸载");
    }
}

fn seed_three_cow_edits(lab: &Scratch, w1: &CowDir, w2: &CowDir, w3: &CowDir) {
    std::fs::write(w1.path.join("w1_only.txt"), "w1\n").unwrap();
    std::fs::write(w1.path.join("w1_edit.txt"), "edited-by-w1\n").unwrap();
    aigit(lab, &w1.path, &["publish"]);
    std::fs::create_dir_all(w2.path.join("own")).unwrap();
    std::fs::write(w2.path.join("own/w2.txt"), "w2\n").unwrap();
    std::fs::remove_file(w2.path.join("w2_del.txt")).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(w2.path.join("dir1/shared_1.txt"))
        .unwrap();
    aigit(lab, &w2.path, &["publish"]);
    std::fs::write(w3.path.join("w3_only.txt"), "w3\n").unwrap();
    std::fs::rename(w3.path.join("w3_src.txt"), w3.path.join("w3_dst.txt")).unwrap();
    aigit(lab, &w3.path, &["publish"]);
}

#[test]
fn multi_cow_dirs_follow_series_of_landings_and_prune() {
    if !expensive() || !fuse_or_skip("multi_cow_dirs_follow_series_of_landings_and_prune") {
        return;
    }
    let lab = Scratch::new("stress-multi");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let driver = lab.path("driver");
    aigit(&lab, &repo, &["connect", driver.to_str().unwrap()]);
    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    let store = w1.store.clone();
    seed_three_cow_edits(&lab, &w1, &w2, &w3);

    for round in 1..=12 {
        let idx = round % 16;
        let path = format!("dir{}/shared_{idx}.txt", idx % 4);
        lab.write(
            &format!("driver/{path}"),
            &format!("round-{round}-{}\n", "x".repeat(round * 13)),
        );
        if round % 3 == 1 {
            lab.write(
                &format!("driver/added/r{round}.txt"),
                &format!("added-{round}\n"),
            );
        }
        if round == 4 {
            let _ = std::fs::remove_file(driver.join("dir3/shared_15.txt"));
        } else if round == 8 {
            lab.write("driver/dir3/shared_15.txt", "reborn-at-8\n");
        }
        aigit(&lab, &driver, &["land"]);
        if round % 3 == 0 {
            run_prune(
                &lab,
                &repo,
                &["--store", store.to_str().unwrap(), "--expire", "0"],
            );
        }
    }

    let final_main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    for w in [&w1, &w2, &w3] {
        wait_until("cow dir catches up", Duration::from_secs(60), || {
            git(&lab, &w.path, &["rev-parse", "HEAD"]) == final_main
        });
        assert_eq!(
            aigit_readfs::read_lower(&w.layer).unwrap(),
            Some(store.join(&final_main))
        );
    }
    assert_shared_files_match_main(&lab, &repo, &w1.path, &final_main, &["w1_edit.txt"]);
    assert_eq!(
        aigit_readfs::changes(&w1.layer).unwrap().changed,
        [".git", "w1_edit.txt", "w1_only.txt"]
    );
    assert_shared_files_match_main(&lab, &repo, &w2.path, &final_main, &["w2_del.txt"]);
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().changed,
        [".git", "own/w2.txt"]
    );
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().deleted,
        ["w2_del.txt"]
    );
    assert_shared_files_match_main(&lab, &repo, &w3.path, &final_main, &["w3_src.txt"]);
    assert_eq!(
        aigit_readfs::changes(&w3.layer).unwrap().changed,
        [".git", "w3_dst.txt", "w3_only.txt"]
    );
    assert_eq!(
        aigit_readfs::changes(&w3.layer).unwrap().deleted,
        ["w3_src.txt"]
    );

    run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(store_commit_dirs(&store), vec![final_main]);
    for w in [&w1, &w2, &w3] {
        cow_unmount(&lab, &w.layer);
        assert!(!mounted(&w.path));
    }
    assert!(mounts_under(&lab.root).is_empty());
}

#[test]
fn kill_follow_mid_swap_recovers_cleanly_without_leaks() {
    if !expensive() || !fuse_or_skip("kill_follow_mid_swap_recovers_cleanly_without_leaks") {
        return;
    }
    let lab = Scratch::new("stress-kill");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    std::fs::write(w2.path.join("w2_keep.txt"), "keep\n").unwrap();
    aigit(&lab, &w2.path, &["publish"]);

    let done_counter = install_kill_follow_wrapper(&lab, &w2.path);
    let mut saw_orphan_tmp = false;
    for i in 1..=3 {
        lab.write("w1/dir0/shared_0.txt", &format!("after-kill-{i}\n"));
        aigit(&lab, &w1, &["land"]);
        wait_until("follow attempt finishes", Duration::from_secs(15), || {
            std::fs::read_to_string(&done_counter)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(0)
                >= i
        });
        if i <= 2
            && std::fs::read_dir(&w2.store)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        {
            saw_orphan_tmp = true;
        }
    }
    assert!(saw_orphan_tmp, "强杀建下层应留下孤儿 .tmp-* 目录");
    let main3 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert!(lab.path("pause-follow-1/reached").is_file());
    assert!(lab.path("pause-follow-2/reached").is_file());
    wait_until("w2 recovers", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main3
    });
    assert_shared_files_match_main(&lab, &repo, &w2.path, &main3, &[]);

    // 强杀守护后自动清死挂载重挂再跟主干。
    send_sig(w2.pid, "-9");
    wait_until("dead mount", Duration::from_secs(10), || {
        std::fs::read_dir(&w2.path).is_err()
    });
    lab.write("w1/dir1/shared_1.txt", "landed-while-dead\n");
    aigit(&lab, &w1, &["land"]);

    let (mut guard, _) = spawn_remount_by_path(&lab, &repo, &w2.path);
    assert!(mounted(&w2.path));
    lab.write("w1/dir2/shared_2.txt", "landed-after-remount\n");
    aigit(&lab, &w1, &["land"]);
    let main5 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_until("w2 follows after remount", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main5
    });
    assert_shared_files_match_main(&lab, &repo, &w2.path, &main5, &[]);
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().changed,
        [".git", "w2_keep.txt"]
    );

    // 孤儿 `.tmp-*` 可能已由第 3 轮成功 `cow follow` 顺带自动清理（C7 #2），或由本次手动 `prune` 清理；
    // 无论哪条路径清掉，最终都不能有 `.tmp-*`/`.trash-*` 残留，且只剩 `main5`。
    run_prune(
        &lab,
        &repo,
        &["--store", w2.store.to_str().unwrap(), "--expire", "0"],
    );
    assert!(
        !std::fs::read_dir(&w2.store).unwrap().flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(".tmp-") || n.starts_with(".trash-")
        }),
        "清理后不应残留孤儿 .tmp-* 或 .trash-*"
    );
    assert_eq!(store_commit_dirs(&w2.store), vec![main5]);

    cow_unmount(&lab, &w2.layer);
    assert!(guard.child.take().unwrap().wait().unwrap().success());
    assert!(mounts_under(&lab.root).is_empty());
}

#[test]
fn repeated_mount_unmount_and_concurrent_prune() {
    if !expensive() || !fuse_or_skip("repeated_mount_unmount_and_concurrent_prune") {
        return;
    }
    let lab = Scratch::new("stress-remount");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);

    std::fs::write(w2.path.join("w2_own.txt"), "persist-w2\n").unwrap();
    std::fs::remove_file(w2.path.join("del_me.txt")).unwrap();
    aigit(&lab, &w2.path, &["publish"]);
    std::fs::write(w3.path.join("w3_own.txt"), "persist-w3\n").unwrap();
    aigit(&lab, &w3.path, &["publish"]);

    let stop = Arc::new(AtomicBool::new(false));
    let pruner = {
        let (stop, store, repo) = (Arc::clone(&stop), w2.store.clone(), repo.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = lower::prune(&lower::PruneOptions {
                    store: store.clone(),
                    repo: Some(repo.clone()),
                    expire: Duration::ZERO,
                    extra_layers: vec![],
                    dry_run: false,
                });
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };

    let (mut w2_pid, mut w2_guard) = (w2.pid, None::<DaemonGuard>);
    let (mut w3_pid, mut w3_guard) = (w3.pid, None::<DaemonGuard>);
    for round in 0..16 {
        if round % 2 == 1 {
            lab.write("w1/dir0/shared_0.txt", &format!("cycle-{round}\n"));
            aigit(&lab, &w1, &["land"]);
        }
        let (target, pid, guard_slot) = if round % 2 == 0 {
            (&w2, &mut w2_pid, &mut w2_guard)
        } else {
            (&w3, &mut w3_pid, &mut w3_guard)
        };
        aigit(
            &lab,
            &target.path,
            &["hold", "--key", "remount", "--for", "30"],
        );
        aigit_plugin_kit::testing::wait_center_idle(
            &repo.join(".git/aigit"),
            &[],
            Duration::from_secs(10),
        );
        stop_target_round(&lab, target, *pid, guard_slot, round);

        let (guard, new_pid) = spawn_remount_by_path(&lab, &repo, &target.path);
        *guard_slot = Some(guard);
        *pid = new_pid;
        aigit(
            &lab,
            &target.path,
            &["hold", "--key", "remount", "--release"],
        );
        let _ = read(target.path.join("dir0/shared_0.txt"));
        if round % 2 == 0 {
            assert_eq!(read(w2.path.join("w2_own.txt")), "persist-w2\n");
            assert!(!w2.path.join("del_me.txt").exists());
        } else {
            assert_eq!(read(w3.path.join("w3_own.txt")), "persist-w3\n");
        }
    }

    stop.store(true, Ordering::Relaxed);
    pruner.join().unwrap();
    lab.write("w1/dir0/shared_0.txt", "final-cycle\n");
    aigit(&lab, &w1, &["land"]);
    let final_main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    for w in [&w2, &w3] {
        wait_until("catch up final", Duration::from_secs(30), || {
            git(&lab, &w.path, &["rev-parse", "HEAD"]) == final_main
        });
    }
    assert_shared_files_match_main(&lab, &repo, &w2.path, &final_main, &["del_me.txt"]);
    assert_shared_files_match_main(&lab, &repo, &w3.path, &final_main, &[]);
    cow_unmount(&lab, &w2.layer);
    cow_unmount(&lab, &w3.layer);
    drop((w2_guard, w3_guard));
    run_prune(
        &lab,
        &repo,
        &["--store", w2.store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(store_commit_dirs(&w2.store), vec![final_main]);
    assert!(mounts_under(&lab.root).is_empty());
}
