//! 自动清理锁串行化与冷却快路径回归测试：
//! 1. `.prune.lock` 已忙时，`cow prune --auto` 非阻塞跳过、不进入扫描；
//! 2. 并发 `spawn_auto_prune_if_needed` 不探测 `.prune.lock`，绝不引起 `prune_auto` 假忙跳过；
//! 3. 后台 runner 持 `.prune.lock` 复核冷却：手动清理先完成时，迟到 runner 干净跳过且不覆写冷却；
//! 4. 冷却期内 `cow follow` 直接无锁短路，不拉起后台清理。

#![cfg(target_os = "linux")]

mod common;

use aigit_plugin_kit::fsutil;
use aigit_readfs::config::RepoCtx;
use aigit_readfs::lower;
use common::{
    MountCleanup, PauseGuard, Scratch, WAIT_LIMIT, cow_connect, fuse_or_skip, git, git_env as env,
    parse_json as json, readfs, repo_with_commits, run_prune, set_mtime_ago, settle_repo,
    wait_child_output, wait_for_ok,
};
use serde_json::{Value, json as json_val};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn read_last_prune(store: &Path) -> Value {
    let raw = std::fs::read_to_string(store.join(".last-prune")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn write_cooldown(store: &Path, age_secs: u64, cooldown_secs: u64) {
    let at = now_unix_secs().saturating_sub(age_secs);
    let body = json_val!({ "at": at, "cooldown_secs": cooldown_secs }).to_string();
    std::fs::write(store.join(".last-prune"), body).unwrap();
}

fn commit_and_advance_main(lab: &Scratch, repo: &Path, tag: &str) -> String {
    lab.write("repo/foo.txt", &format!("{tag}\n"));
    lab.write(&format!("repo/{tag}.txt"), &format!("body-{tag}\n"));
    git(lab, repo, &["add", "-A"]);
    git(lab, repo, &["commit", "-q", "-m", tag]);
    let head = git(lab, repo, &["rev-parse", "HEAD"]);
    git(lab, repo, &["update-ref", "refs/aigit/main", &head]);
    head
}

fn spawn_cow_follow(
    lab: &Scratch,
    workdir: &Path,
    old_main: &str,
    new_main: &str,
    pause_env: Option<&str>,
) -> Child {
    let mut cmd = readfs();
    cmd.args(["cow", "follow"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(val) = pause_env {
        cmd.env("AIGIT_READFS_TEST_PAUSE", val);
    }
    let mut child = env(lab, &mut cmd).spawn().unwrap();
    let payload = json_val!({
        "dir": workdir.display().to_string(),
        "old_main": old_main,
        "new_main": new_main,
    })
    .to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child
}

fn spawn_auto_prune(lab: &Scratch, repo: &Path, store: &Path, pause_env: Option<&str>) -> Child {
    let mut cmd = readfs();
    cmd.current_dir(repo)
        .args(["cow", "prune", "--auto", "--store"])
        .arg(store)
        .arg("--repo")
        .arg(repo.join(".git"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(val) = pause_env {
        cmd.env("AIGIT_READFS_TEST_PAUSE", val);
    }
    env(lab, &mut cmd).spawn().unwrap()
}

fn wait_json(what: &str, child: Child) -> Value {
    let out = wait_child_output(what, child, WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{what} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
}

#[test]
fn concurrent_spawn_checks_never_cause_spurious_auto_prune_skip() {
    let lab = Scratch::new("prune-no-probe-skip");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "0"]);

    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();

    // 4 个并发线程高频调用 `spawn_auto_prune_if_needed`，因前台绝不探 `.prune.lock`，
    // `prune_auto` 不会遇到假 `WouldBlock` 漏清。
    let mut prober_ctx = RepoCtx::discover(&repo).unwrap();
    prober_ctx.config.auto_prune = Some("100".to_string());
    prober_ctx.config.prune_expire = Some("7d".to_string());
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let stop_t = Arc::clone(&stop);
        let ctx_t = prober_ctx.clone();
        let store_t = store.clone();
        handles.push(std::thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                let _ = lower::spawn_auto_prune_if_needed(&ctx_t, &store_t).unwrap();
            }
        }));
    }

    for round in 0..12 {
        lower::build(&repo, &store, &commits[0], None).unwrap();
        set_mtime_ago(&store.join(&commits[0]), 48 * 3600);
        set_mtime_ago(
            &store.join(".locks").join(format!("{}.lock", commits[0])),
            48 * 3600,
        );
        let _ = std::fs::remove_file(store.join(".last-prune"));

        let report = lower::prune_auto(&repo, &store)
            .unwrap()
            .unwrap_or_else(|| {
                panic!("第 {round} 轮 prune_auto 不应因并发前检发生假忙跳过");
            });
        assert_eq!(report.pruned, vec![commits[0].clone()], "round={round}");
        assert!(!store.join(&commits[0]).exists(), "round={round}");
    }

    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn busy_lock_and_cooldown_prevent_duplicate_work_and_backoff_clobbering() {
    if !fuse_or_skip("busy_lock_and_cooldown_prevent_duplicate_work_and_backoff_clobbering") {
        return;
    }
    let lab = Scratch::new("prune-single-lock");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    lower::build(&repo, store, &commits[0], None).unwrap();

    // 1) 持 `.prune.lock` 时，`cow prune --auto` 非阻塞跳过且不触达扫描。
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let busy_lock = fsutil::lock_exclusive(&store.join(".prune.lock")).unwrap();
    let pause_scan = PauseGuard::new(lab.path("pause-busy-scan"));
    let env_scan = pause_scan.env_val("auto_prune_before_count");
    let busy_out = wait_json(
        "auto prune skips when busy",
        spawn_auto_prune(&lab, &repo, store, Some(&env_scan)),
    );
    assert_eq!(busy_out["skipped"], true, "{busy_out}");
    assert!(!pause_scan.reached_path().exists());
    drop(busy_lock);

    // 2) 未过期超阈值走 Backoff 延长冷却（300 -> 600）；冷却期内再次调用跳过且不二次翻倍。
    write_cooldown(store, 1000, 300);
    let b1 = wait_json("first backoff", spawn_auto_prune(&lab, &repo, store, None));
    assert_eq!(b1["skipped"], true, "{b1}");
    let after_b1 = read_last_prune(store);
    assert_eq!(after_b1["cooldown_secs"], 600, "{after_b1}");

    let b2 = wait_json(
        "second during cooldown",
        spawn_auto_prune(&lab, &repo, store, None),
    );
    assert_eq!(b2["skipped"], true, "{b2}");
    assert_eq!(read_last_prune(store), after_b1);

    // 3) 冷却期内 `cow follow` 直接短路，不拉起后台进程（即使存在孤儿目录）。
    let _ = std::fs::remove_file(store.join(".prune.log"));
    let m1 = commit_and_advance_main(&lab, &repo, "cool1");
    let orphan = store.join(".tmp-cooldown-shortcircuit");
    std::fs::create_dir_all(&orphan).unwrap();
    let r_cool = wait_json(
        "cow follow short-circuits during cooldown",
        spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, None),
    );
    assert!(
        r_cool["prune_started"].is_null(),
        "冷却期内 cow follow 不应拉起后台清理：{r_cool}"
    );
    assert!(!store.join(".prune.log").exists());

    // 4) 过冷却后拉起后台 runner；手动清理抢先完成后，迟到 runner 在 `.prune.lock` 内复核冷却跳过，不覆写冷却。
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let m2 = commit_and_advance_main(&lab, &repo, "man1");
    let pause_runner = PauseGuard::new(lab.path("pause-late-runner"));
    let env_runner = pause_runner.env_val("auto_prune_runner_before_lock");
    let r_spawn = wait_json(
        "cow follow spawns runner",
        spawn_cow_follow(&lab, &w2.path, &m1, &m2, Some(&env_runner)),
    );
    assert_eq!(r_spawn["prune_started"], true, "{r_spawn}");
    pause_runner.wait_reached("detached runner paused before .prune.lock");

    let manual = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(
        manual["pruned_tmp"],
        json_val!([".tmp-cooldown-shortcircuit"]),
        "{manual}"
    );
    let after_manual = read_last_prune(store);
    assert_eq!(after_manual["cooldown_secs"], 300, "{after_manual}");

    pause_runner.release();
    wait_for_ok("late runner writes skipped log", || {
        let raw = std::fs::read_to_string(store.join(".prune.log")).map_err(|e| e.to_string())?;
        let line = raw
            .lines()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| "empty log".to_string())?;
        let v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if v["skipped"] == true {
            Ok(())
        } else {
            Err(format!("expected skipped=true, got {v}"))
        }
    });
    assert_eq!(read_last_prune(store), after_manual);
}
