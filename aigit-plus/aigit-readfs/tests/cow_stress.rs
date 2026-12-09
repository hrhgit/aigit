//! 写时复制重度测试（`AIGIT_TEST_LONG=1` 才跑，见 `docs/core/testing.md`）：
//!
//! - 多个写时复制目录同时跟一串主干落地并交错清理旧下层；
//! - 中途杀掉 `cow follow` 进程以及强杀 `cow mount` 守护进程后恢复；
//! - 反复挂卸（正常卸载、`SIGTERM`、`SIGKILL`）叠加后台并发 `cow prune --expire 0`。
//!
//! 全部核对上层只留自己的改动、内容和主干一致、没有泄漏的挂载和下层。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::lower;
use common::{
    Scratch, aigit, expensive, fuse_or_skip, git, git_env as env, mounted, mounts_under,
    parse_json as json, readfs,
};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

struct CowDir {
    path: PathBuf,
    layer: PathBuf,
    store: PathBuf,
    pid: u32,
}

/// 保证测试结束或 panic 时清理所有由测试挂上的写时复制目录。
struct MountCleanup {
    layers: Vec<PathBuf>,
    root: PathBuf,
}

impl Drop for MountCleanup {
    fn drop(&mut self) {
        for layer in &self.layers {
            let _ = readfs()
                .args(["cow", "unmount", "--layer"])
                .arg(layer)
                .output();
        }
        for mp in mounts_under(&self.root) {
            let _ = aigit_readfs::clean_mountpoint(&mp);
        }
    }
}

fn cow_connect(lab: &Scratch, repo: &Path, path: &Path, cleanup: &mut MountCleanup) -> CowDir {
    let mut cmd = readfs();
    cmd.current_dir(repo).args(["cow", "connect"]).arg(path);
    let out = env(lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow connect {} failed: stdout={} stderr={}",
        path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = json(&out);
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    cleanup.layers.push(layer.clone());
    CowDir {
        path: PathBuf::from(said["path"].as_str().unwrap()),
        layer,
        store: PathBuf::from(said["store"].as_str().unwrap()),
        pid: said["pid"].as_u64().unwrap() as u32,
    }
}

fn cow_unmount(lab: &Scratch, layer: &Path) {
    let mut cmd = readfs();
    cmd.args(["cow", "unmount", "--layer"]).arg(layer);
    let out = env(lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow unmount failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn spawn_remount(lab: &Scratch, repo: &Path, path: &Path) -> (Child, u32) {
    let mut cmd = readfs();
    cmd.current_dir(repo)
        .args(["cow", "mount"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = env(lab, &mut cmd).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "cow mount 提前退出");
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let pid = ready["pid"].as_u64().unwrap() as u32;
    (child, pid)
}

fn run_prune_now(lab: &Scratch, repo: &Path, store: &Path) -> Value {
    let mut cmd = readfs();
    cmd.current_dir(repo)
        .args(["cow", "prune", "--store"])
        .arg(store)
        .args(["--expire", "0"]);
    let out = env(lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow prune failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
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
    let list = git(lab, repo, &["ls-tree", "-r", "--name-only", main]);
    for rel in list.lines() {
        if rel.is_empty() || skip.contains(&rel) {
            continue;
        }
        let expected = git(lab, repo, &["show", &format!("{main}:{rel}")]);
        let actual = std::fs::read_to_string(wt.join(rel))
            .unwrap_or_else(|e| panic!("读 {}/{rel} 失败：{e}", wt.display()));
        assert_eq!(
            actual.trim_end_matches('\n'),
            expected.trim_end_matches('\n'),
            "{}/{rel} 与主干 {main} 不一致",
            wt.display()
        );
    }
}

/// 多个写时复制目录同时跟 12 次连续主干落地，中途交错清理旧下层：
/// 核对上层只留各自改动、共享文件和主干一致、没有泄漏的挂载和下层。
#[test]
fn multi_cow_dirs_follow_series_of_landings_and_prune() {
    if !expensive() || !fuse_or_skip("multi_cow_dirs_follow_series_of_landings_and_prune") {
        return;
    }
    let lab = Scratch::new("stress-multi");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let driver = lab.path("driver");
    aigit(&lab, &repo, &["connect", driver.to_str().unwrap()]);

    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    let store = w1.store.clone();

    // 三个目录各自留下不同的上层改动（新增、修改、删除、改名、以及打开来写但未改的空副本）。
    std::fs::write(w1.path.join("w1_only.txt"), "w1\n").unwrap();
    std::fs::write(w1.path.join("w1_edit.txt"), "edited-by-w1\n").unwrap();
    aigit(&lab, &w1.path, &["publish"]);

    std::fs::create_dir_all(w2.path.join("own")).unwrap();
    std::fs::write(w2.path.join("own/w2.txt"), "w2\n").unwrap();
    std::fs::remove_file(w2.path.join("w2_del.txt")).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(w2.path.join("dir1/shared_1.txt"))
        .unwrap();
    aigit(&lab, &w2.path, &["publish"]);

    std::fs::write(w3.path.join("w3_only.txt"), "w3\n").unwrap();
    std::fs::rename(w3.path.join("w3_src.txt"), w3.path.join("w3_dst.txt")).unwrap();
    aigit(&lab, &w3.path, &["publish"]);

    // 连续 12 次主干落地：改、增、删共享文件，每 3 次穿插跑一次 `cow prune --expire 0`。
    for round in 1..=12 {
        let idx = round % 16;
        let path = format!("dir{}/shared_{idx}.txt", idx % 4);
        lab.write(
            &format!("driver/{path}"),
            &format!("round-{round}-payload-{}\n", "x".repeat(round * 13)),
        );
        if round % 3 == 1 {
            lab.write(
                &format!("driver/added/r{round}.txt"),
                &format!("added-{round}\n"),
            );
        }
        if round == 4 {
            let _ = std::fs::remove_file(driver.join("dir3/shared_15.txt"));
        }
        if round == 8 {
            lab.write("driver/dir3/shared_15.txt", "reborn-at-8\n");
        }
        aigit(&lab, &driver, &["land"]);
        if round % 3 == 0 {
            let _ = run_prune_now(&lab, &repo, &store);
        }
    }

    let final_main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    for w in [&w1, &w2, &w3] {
        aigit_plugin_kit::testing::wait_until(
            "cow dir catches up",
            Duration::from_secs(60),
            || git(&lab, &w.path, &["rev-parse", "HEAD"]) == final_main,
        );
    }

    // 核对内容与主干一致、各自改动完好、上层没有多余副本。
    assert_shared_files_match_main(&lab, &repo, &w1.path, &final_main, &["w1_edit.txt"]);
    assert_eq!(read(w1.path.join("w1_only.txt")), "w1\n");
    assert_eq!(read(w1.path.join("w1_edit.txt")), "edited-by-w1\n");
    let c1 = aigit_readfs::changes(&w1.layer).unwrap();
    assert_eq!(c1.changed, [".git", "w1_edit.txt", "w1_only.txt"], "{c1:?}");

    assert_shared_files_match_main(&lab, &repo, &w2.path, &final_main, &["w2_del.txt"]);
    assert!(!w2.path.join("w2_del.txt").exists());
    assert_eq!(read(w2.path.join("own/w2.txt")), "w2\n");
    let c2 = aigit_readfs::changes(&w2.layer).unwrap();
    assert_eq!(c2.changed, [".git", "own/w2.txt"], "{c2:?}");
    assert_eq!(c2.deleted, ["w2_del.txt"], "{c2:?}");

    assert_shared_files_match_main(&lab, &repo, &w3.path, &final_main, &["w3_src.txt"]);
    assert!(!w3.path.join("w3_src.txt").exists());
    assert_eq!(read(w3.path.join("w3_dst.txt")), "mv-w3\n");
    let c3 = aigit_readfs::changes(&w3.layer).unwrap();
    assert_eq!(c3.changed, [".git", "w3_dst.txt", "w3_only.txt"], "{c3:?}");
    assert_eq!(c3.deleted, ["w3_src.txt"], "{c3:?}");

    for w in [&w1, &w2, &w3] {
        assert_eq!(
            aigit_readfs::read_lower(&w.layer).unwrap(),
            Some(store.join(&final_main))
        );
    }

    // 最终清理：库里只剩最新主干一份，无残留临时目录或旧下层。
    let _ = run_prune_now(&lab, &repo, &store);
    assert_eq!(store_commit_dirs(&store), vec![final_main]);

    // 全部卸载：无残留挂载。
    for w in [&w1, &w2, &w3] {
        cow_unmount(&lab, &w.layer);
        assert!(!mounted(&w.path));
    }
    assert!(
        mounts_under(&lab.root).is_empty(),
        "不应留任何挂载：{:?}",
        mounts_under(&lab.root)
    );
}

/// 中途杀掉 `cow follow` 进程、以及强杀 `cow mount` 守护进程后重挂：
/// 核对都能自动恢复跟上主干、上层干净、孤儿 `.tmp-*` 与旧下层可清、无泄漏挂载。
#[test]
fn kill_follow_mid_swap_recovers_cleanly_without_leaks() {
    if !expensive() || !fuse_or_skip("kill_follow_mid_swap_recovers_cleanly_without_leaks") {
        return;
    }
    let lab = Scratch::new("stress-kill");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    std::fs::write(w2.path.join("w2_keep.txt"), "keep\n").unwrap();
    aigit(&lab, &w2.path, &["publish"]);

    // 包装 `aigit.followCommand`：前两次启动真正的 `cow follow` 后中途用 SIGKILL 杀掉，
    // 第 3 次起正常跑完。用独立完成计数文件，保证每次尝试都已收尾再落下一笔。
    let orig_cmd = git(&lab, &w2.path, &["config", "--get", "aigit.followCommand"]);
    let counter = lab.path("follow-attempts.txt");
    let done_counter = lab.path("follow-done.txt");
    let wrapper = lab.path("kill-follow.sh");
    let script = format!(
        r#"#!/bin/sh
n=0
[ -f '{counter}' ] && n=$(cat '{counter}')
n=$((n + 1))
printf '%s\n' "$n" > '{counter}'
if [ "$n" -le 2 ]; then
    tmp=$(mktemp)
    cat > "$tmp"
    sh -c "exec $1" < "$tmp" &
    pid=$!
    sleep 0.002
    kill -9 "$pid" 2>/dev/null || true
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
    );
    std::fs::write(&wrapper, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wrapped = format!(
        "'{}' '{}'",
        wrapper.display(),
        orig_cmd.replace('\'', r"'\''")
    );
    git(
        &lab,
        &w2.path,
        &["config", "--worktree", "aigit.followCommand", &wrapped],
    );

    // 连续落地 3 次：前 2 次 follow 被中途强杀，第 3 次成功跟上。
    for i in 1..=3 {
        lab.write("w1/dir0/shared_0.txt", &format!("after-kill-{i}\n"));
        aigit(&lab, &w1, &["land"]);
        let start = std::time::Instant::now();
        loop {
            let got: usize = std::fs::read_to_string(&done_counter)
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            if got >= i {
                break;
            }
            if start.elapsed() >= Duration::from_secs(15) {
                let log =
                    std::fs::read_to_string(repo.join(".git/aigit/queue.log")).unwrap_or_default();
                let st = aigit(&lab, &w2.path, &["status"]);
                panic!("round {i}: follow-done={got} (< {i}), status={st}, queue.log={log}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    let main3 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until(
        "w2 recovers after killed follow",
        Duration::from_secs(30),
        || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main3,
    );
    assert_shared_files_match_main(&lab, &repo, &w2.path, &main3, &[]);
    assert_eq!(
        std::fs::read_to_string(w2.path.join("w2_keep.txt")).unwrap(),
        "keep\n"
    );

    // 再强杀 `cow mount` 守护进程本身，期间主干前进，重挂后再跟上主干。
    let _ = Command::new("kill")
        .args(["-9", &w2.pid.to_string()])
        .status();
    aigit_plugin_kit::testing::wait_until("dead mount detected", Duration::from_secs(10), || {
        std::fs::read_dir(&w2.path).is_err()
    });
    lab.write("w1/dir1/shared_1.txt", "landed-while-dead\n");
    aigit(&lab, &w1, &["land"]);

    // 直接 `cow mount <路径>` 应自动清理断连挂载点并重新挂上。
    let (mut child, _pid) = spawn_remount(&lab, &repo, &w2.path);
    assert!(mounted(&w2.path));
    lab.write("w1/dir2/shared_2.txt", "landed-after-remount\n");
    aigit(&lab, &w1, &["land"]);
    let main5 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until(
        "w2 follows after remount",
        Duration::from_secs(30),
        || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main5,
    );

    assert_shared_files_match_main(&lab, &repo, &w2.path, &main5, &[]);
    assert_eq!(
        std::fs::read_to_string(w2.path.join("w2_keep.txt")).unwrap(),
        "keep\n"
    );
    let c2 = aigit_readfs::changes(&w2.layer).unwrap();
    assert_eq!(c2.changed, [".git", "w2_keep.txt"], "{c2:?}");

    let _ = run_prune_now(&lab, &repo, &w2.store);
    assert_eq!(store_commit_dirs(&w2.store), vec![main5]);

    cow_unmount(&lab, &w2.layer);
    let code = child.wait().unwrap().code();
    assert!(
        matches!(code, Some(0 | 141)),
        "unexpected exit code: {code:?}"
    );
    assert!(mounts_under(&lab.root).is_empty());
}

/// 反复挂卸（正常 unmount、`SIGTERM`、`SIGKILL`）叠加后台线程持续 `cow prune --expire 0`：
/// 活挂载绝不丢下层、上层改动和白名单始终完好、最后零残留挂载与旧下层。
#[test]
fn repeated_mount_unmount_and_concurrent_prune() {
    if !expensive() || !fuse_or_skip("repeated_mount_unmount_and_concurrent_prune") {
        return;
    }
    let lab = Scratch::new("stress-remount");
    let repo = make_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);

    std::fs::write(w2.path.join("w2_own.txt"), "persist-w2\n").unwrap();
    std::fs::remove_file(w2.path.join("del_me.txt")).unwrap();
    aigit(&lab, &w2.path, &["publish"]);
    std::fs::write(w3.path.join("w3_own.txt"), "persist-w3\n").unwrap();
    aigit(&lab, &w3.path, &["publish"]);

    // 后台线程持续用 `--expire 0` 清理下层库。
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let store_bg = w2.store.clone();
    let repo_bg = repo.clone();
    let pruner = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let _ = lower::prune(&lower::PruneOptions {
                store: store_bg.clone(),
                repo: Some(repo_bg.clone()),
                expire: Duration::ZERO,
                extra_layers: vec![],
                dry_run: false,
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let mut w2_pid = w2.pid;
    let mut w2_child: Option<Child> = None;
    let mut w3_pid = w3.pid;
    let mut w3_child: Option<Child> = None;

    for round in 0..16 {
        if round % 2 == 1 {
            lab.write("w1/dir0/shared_0.txt", &format!("cycle-{round}\n"));
            aigit(&lab, &w1, &["land"]);
        }
        // 交替折腾 w2 和 w3：先用 aigit hold 避开正做到一半的 follow settle，再测正常卸载 / SIGTERM / SIGKILL 后重挂。
        let (target, pid, child_slot) = if round % 2 == 0 {
            (&w2, &mut w2_pid, &mut w2_child)
        } else {
            (&w3, &mut w3_pid, &mut w3_child)
        };
        aigit(
            &lab,
            &target.path,
            &["hold", "--key", "remount", "--for", "30"],
        );
        match round % 3 {
            0 => {
                cow_unmount(&lab, &target.layer);
                if let Some(mut c) = child_slot.take() {
                    let _ = c.wait();
                }
            }
            1 => {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
                if let Some(mut c) = child_slot.take() {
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
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
                if let Some(mut c) = child_slot.take() {
                    let _ = c.wait();
                }
                aigit_plugin_kit::testing::wait_until(
                    "dead after kill",
                    Duration::from_secs(5),
                    || std::fs::read_dir(&target.path).is_err(),
                );
                let _ = aigit_readfs::clean_mountpoint(&target.path);
            }
        }
        assert!(!mounted(&target.path), "round {round}: 应已卸载");

        let (child, new_pid) = spawn_remount(&lab, &repo, &target.path);
        *child_slot = Some(child);
        *pid = new_pid;
        assert!(mounted(&target.path));
        aigit(
            &lab,
            &target.path,
            &["hold", "--key", "remount", "--release"],
        );
        // 重挂后立即核对共享文件与各自改动都在，绝不因并发 prune 出现 ENOENT。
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

    // 落地最后一笔触发两目录全部跟上最新主干。
    lab.write("w1/dir0/shared_0.txt", "final-cycle\n");
    aigit(&lab, &w1, &["land"]);
    let final_main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    for w in [&w2, &w3] {
        aigit_plugin_kit::testing::wait_until("catch up final", Duration::from_secs(30), || {
            git(&lab, &w.path, &["rev-parse", "HEAD"]) == final_main
        });
    }
    assert_shared_files_match_main(&lab, &repo, &w2.path, &final_main, &["del_me.txt"]);
    assert_shared_files_match_main(&lab, &repo, &w3.path, &final_main, &[]);
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().changed,
        [".git", "w2_own.txt"]
    );
    assert_eq!(
        aigit_readfs::changes(&w3.layer).unwrap().changed,
        [".git", "w3_own.txt"]
    );

    cow_unmount(&lab, &w2.layer);
    cow_unmount(&lab, &w3.layer);
    if let Some(mut c) = w2_child.take() {
        let _ = c.wait();
    }
    if let Some(mut c) = w3_child.take() {
        let _ = c.wait();
    }

    let _ = run_prune_now(&lab, &repo, &w2.store);
    assert_eq!(store_commit_dirs(&w2.store), vec![final_main]);
    assert!(mounts_under(&lab.root).is_empty());
}
