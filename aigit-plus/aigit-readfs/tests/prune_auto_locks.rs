//! 自动清理两处最小锁保护的确定性屏障回归测试：
//! 1. `spawn_auto_prune_if_needed` 扫描前对 `.prune.lock` 做忙锁探测：锁已忙时不进入
//!    `count_candidates` 且不起后台子进程；扫描期间新启动清理时仍由扫描后最终忙锁检查拦截；
//! 2. `AutoDecision::Backoff` 拿 `.prune.lock` 后复核最新 `.last-prune`：两个 `cow follow`
//!    基于同一旧 cooldown 快照先后走 `Backoff` 只延长一次，且手动/自动清理重置冷却后迟到
//!    `Backoff` 不覆写或翻倍新值。

#![cfg(target_os = "linux")]

mod common;

use aigit_plugin_kit::fsutil;
use aigit_readfs::lower;
use common::{
    MountCleanup, PauseGuard, Scratch, WAIT_LIMIT, cow_connect, fuse_or_skip, git, git_env as env,
    parse_json as json, readfs, repo_with_commits, run_prune, run_timeout, settle_repo,
    wait_child_output,
};
use serde_json::{Value, json as json_val};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Stdio};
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

fn write_expired_cooldown(store: &Path, age_secs: u64, cooldown_secs: u64) {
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

fn wait_follow_json(what: &str, child: Child) -> Value {
    let out = wait_child_output(what, child, WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{what} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
}

/// 场景一：
/// - `.prune.lock` 已忙时，扫描前忙锁探测立刻返回：`count_candidates` 未开始且没有后台子进程；
/// - 扫描开始时锁空闲、扫描结束后新清理拿走 `.prune.lock` 时，扫描后最终忙锁检查拦截拉起。
#[test]
fn busy_lock_skips_count_scan_and_post_scan_probe_catches_new_prune() {
    if !fuse_or_skip("busy_lock_skips_count_scan_and_post_scan_probe_catches_new_prune") {
        return;
    }
    let lab = Scratch::new("prune-busy-probe");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "0"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    lower::build(&repo, store, &commits[0], None).unwrap();
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let _ = std::fs::remove_file(store.join(".prune.log"));

    let m1 = commit_and_advance_main(&lab, &repo, "probe1");

    // 1) 锁已忙：在扫描前直接返回，不触达 `auto_prune_before_count`，不起后台子进程。
    let busy_lock = fsutil::lock_exclusive(&store.join(".prune.lock")).unwrap();
    let pause_before_count = PauseGuard::new(lab.path("pause-before-count"));
    let env_before_count = pause_before_count.env_val("auto_prune_before_count");
    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, Some(&env_before_count));
    let r_w2 = wait_follow_json("w2 follow while prune lock busy", c_w2);
    assert!(
        r_w2["prune_started"].is_null(),
        "锁已忙时不应拉起后台清理：{r_w2}"
    );
    assert!(
        !pause_before_count.reached_path().exists(),
        "锁已忙时不应进入 count_candidates 扫描"
    );
    assert!(
        !store.join(".prune.log").exists(),
        "锁已忙时不应拉起后台 cow prune --auto"
    );
    drop(busy_lock);

    // 2) 扫描前锁空闲，扫描完成后、最终忙锁检查前由真实手动清理占锁：最终忙锁检查拦截拉起。
    let pause_final = PauseGuard::new(lab.path("pause-final-probe"));
    let env_final = pause_final.env_val("auto_prune_before_final_probe");
    let c_w3 = spawn_cow_follow(&lab, &w3.path, &commits[1], &m1, Some(&env_final));
    pause_final.wait_reached("w3 completed count_candidates and paused before final lock probe");

    let pause_manual = PauseGuard::new(lab.path("pause-manual-prune"));
    let mut manual_cmd = readfs();
    manual_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(store)
        .args(["--expire", "0"])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            pause_manual.env_val("prune_after_collect_refs"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let manual_child = env(&lab, &mut manual_cmd).spawn().unwrap();
    pause_manual.wait_reached("manual prune acquired .prune.lock during scan");

    pause_final.release();
    let r_w3 = wait_follow_json("w3 follow caught by post-scan busy probe", c_w3);
    assert!(
        r_w3["prune_started"].is_null(),
        "扫描后最终忙锁检查应拦住后台拉起：{r_w3}"
    );
    assert!(
        !store.join(".prune.log").exists(),
        "最终忙锁检查拦截后不应产生后台 cow prune --auto 日志"
    );

    pause_manual.release();
    let manual_out = wait_child_output("manual prune finishes", manual_child, WAIT_LIMIT);
    assert!(manual_out.status.success(), "{manual_out:?}");
}

/// 场景二：
/// - 两个 `cow follow` 基于同一旧 cooldown 快照先后走 `Backoff` 时，只有第一个更新一次，
///   第二个拿锁复核发现状态变化后不再次延长；
/// - 手动 `cow prune` 与自动 `cow prune --auto` 重置 cooldown 后，迟到 `Backoff` 不覆盖新值。
#[test]
fn backoff_rechecks_cooldown_under_lock_without_doubling_or_clobbering_resets() {
    if !fuse_or_skip("backoff_rechecks_cooldown_under_lock_without_doubling_or_clobbering_resets") {
        return;
    }
    let lab = Scratch::new("prune-backoff-recheck");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    // 确保 store 有未过期的多份下层（total > 1, expired == 0），触发 `AutoDecision::Backoff`。
    lower::build(&repo, store, &commits[0], None).unwrap();

    // 1) 两个 `cow follow` 基于同一过期快照（300s）先后进入 Backoff：只延长一次到 600s。
    write_expired_cooldown(store, 1000, 300);
    let m1 = commit_and_advance_main(&lab, &repo, "b1");
    let pause_w2 = PauseGuard::new(lab.path("pause-backoff-w2"));
    let pause_w3 = PauseGuard::new(lab.path("pause-backoff-w3"));
    let env_w2 = pause_w2.env_val("auto_prune_before_backoff_lock");
    let env_w3 = pause_w3.env_val("auto_prune_before_backoff_lock");

    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, Some(&env_w2));
    pause_w2.wait_reached("w2 paused before backoff lock on shared stale snapshot");
    let c_w3 = spawn_cow_follow(&lab, &w3.path, &commits[1], &m1, Some(&env_w3));
    pause_w3.wait_reached("w3 paused before backoff lock on same stale snapshot");

    pause_w2.release();
    let r_w2 = wait_follow_json("w2 first backoff", c_w2);
    assert!(r_w2["prune_started"].is_null(), "{r_w2}");
    let after_w2 = read_last_prune(store);
    assert_eq!(
        after_w2["cooldown_secs"], 600,
        "第一个仍有效的 Backoff 应把 300s 延长一次到 600s：{after_w2}"
    );

    pause_w3.release();
    let r_w3 = wait_follow_json("w3 second backoff", c_w3);
    assert!(r_w3["prune_started"].is_null(), "{r_w3}");
    let after_w3 = read_last_prune(store);
    assert_eq!(
        after_w3, after_w2,
        "第二个 Backoff 拿锁复核发现 cooldown 已变化，不得再次翻倍：{after_w3}"
    );

    // 2) 手动 `cow prune` 重置 cooldown 为 300s 后，迟到 `Backoff` 不得覆盖或翻倍。
    write_expired_cooldown(store, 2000, 600);
    let m2 = commit_and_advance_main(&lab, &repo, "b2");
    let pause_manual = PauseGuard::new(lab.path("pause-backoff-manual"));
    let env_manual = pause_manual.env_val("auto_prune_before_backoff_lock");
    let c_w2_manual = spawn_cow_follow(&lab, &w2.path, &m1, &m2, Some(&env_manual));
    pause_manual.wait_reached("w2 paused before backoff lock prior to manual prune reset");

    let manual = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert!(
        !manual["pruned"].as_array().unwrap().is_empty(),
        "手动清理应删掉旧下层并重置冷却：{manual}"
    );
    let after_manual = read_last_prune(store);
    assert_eq!(after_manual["cooldown_secs"], 300, "{after_manual}");

    pause_manual.release();
    let r_w2_manual = wait_follow_json("w2 late backoff after manual prune", c_w2_manual);
    assert!(r_w2_manual["prune_started"].is_null(), "{r_w2_manual}");
    assert_eq!(
        read_last_prune(store),
        after_manual,
        "手动清理重置 cooldown 后，迟到 Backoff 不得覆盖新值"
    );

    // 3) 自动 `cow prune --auto` 重置 cooldown 为 300s 后，迟到 `Backoff` 同样不得覆盖或翻倍。
    lower::build(&repo, store, &commits[0], None).unwrap();
    write_expired_cooldown(store, 2000, 600);
    let m3 = commit_and_advance_main(&lab, &repo, "b3");
    let pause_auto = PauseGuard::new(lab.path("pause-backoff-auto"));
    let env_auto = pause_auto.env_val("auto_prune_before_backoff_lock");
    let c_w2_auto = spawn_cow_follow(&lab, &w2.path, &m2, &m3, Some(&env_auto));
    pause_auto.wait_reached("w2 paused before backoff lock prior to auto prune reset");

    let orphan = store.join(".tmp-auto-reset-orphan");
    std::fs::create_dir_all(&orphan).unwrap();
    let mut auto_cmd = readfs();
    auto_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--auto", "--store"])
        .arg(store)
        .arg("--repo")
        .arg(repo.join(".git"));
    let auto_out = run_timeout("cow prune --auto resets cooldown", env(&lab, &mut auto_cmd));
    assert!(auto_out.status.success(), "{auto_out:?}");
    let auto_json = json(&auto_out);
    assert_eq!(auto_json["skipped"], false, "{auto_json}");
    assert_eq!(
        auto_json["pruned_tmp"],
        json_val!([".tmp-auto-reset-orphan"]),
        "{auto_json}"
    );
    let after_auto = read_last_prune(store);
    assert_eq!(after_auto["cooldown_secs"], 300, "{after_auto}");

    pause_auto.release();
    let r_w2_auto = wait_follow_json("w2 late backoff after auto prune", c_w2_auto);
    assert!(r_w2_auto["prune_started"].is_null(), "{r_w2_auto}");
    assert_eq!(
        read_last_prune(store),
        after_auto,
        "自动清理重置 cooldown 后，迟到 Backoff 不得覆盖新值"
    );
}
