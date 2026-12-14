//! 自动清理调度锁（`.prune-schedule.lock`）的确定性屏障与探锁串行化回归测试：
//! 1. “检查 cooldown -> 启动 runner”窗口中，旧 `Backoff` 写入冷却后不得挡住同批新 `Run`；
//! 2. 后台 runner 启动后、接管 `.prune.lock` 前的占位期内，第二个 `Run` 不得重复拉起，
//!    迟到 `Backoff` 也不得覆写冷却，最终严格只跑唯一一个 runner；
//! 3. 并发探锁与 `cow prune --auto` 经 `.prune-schedule.lock` 串行化，不依赖 `/proc/locks`
//!    且不出现探锁引发的假忙跳过；占位期被手动 `cow prune` 抢先完成后，迟到 runner 复核跳过；
//! 4. runner 启动前失联超过租约时无需 PID 可见性即可自动恢复拉起。

#![cfg(target_os = "linux")]

mod common;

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

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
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

fn parse_prune_log_lines(store: &Path) -> Result<Vec<Value>, String> {
    let path = store.join(".prune.log");
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut lines = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let val: Value =
            serde_json::from_str(line).map_err(|e| format!("non-json line {line:?}: {e}"))?;
        lines.push(val);
    }
    Ok(lines)
}

fn wait_prune_log_count(store: &Path, expected: usize, what: &str) -> Vec<Value> {
    let mut got = Vec::new();
    wait_for_ok(what, || {
        let lines = parse_prune_log_lines(store)?;
        if lines.len() >= expected {
            got = lines;
            Ok(())
        } else {
            Err(format!("log lines={} < {expected}: {lines:?}", lines.len()))
        }
    });
    got
}

/// 场景一：“检查 cooldown -> 启动 runner”窗口中，旧 `Backoff` 先写冷却后不得挡住新 `Run`。
#[test]
fn stale_backoff_in_cooldown_to_launch_window_cannot_block_new_run() {
    if !fuse_or_skip("stale_backoff_in_cooldown_to_launch_window_cannot_block_new_run") {
        return;
    }
    let lab = Scratch::new("prune-backoff-vs-run");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    lower::build(&repo, store, &commits[0], None).unwrap();
    let _ = std::fs::remove_file(store.join(".prune.log"));
    write_expired_cooldown(store, 1000, 300);

    let m1 = commit_and_advance_main(&lab, &repo, "race1");

    // 1) w2 基于过期快照扫到 Backoff（无孤儿且未过期），停在拿调度锁写 Backoff 之前。
    let pause_backoff = PauseGuard::new(lab.path("pause-stale-backoff"));
    let env_backoff = pause_backoff.env_val("auto_prune_before_backoff_lock");
    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, Some(&env_backoff));
    pause_backoff.wait_reached("w2 paused before committing stale backoff");

    // 2) 此时出现孤儿目录；w3 通过冷却检查并扫到 Run，停在启动 runner 前。
    let orphan = store.join(".tmp-stale-backoff-race");
    std::fs::create_dir_all(&orphan).unwrap();
    let pause_run = PauseGuard::new(lab.path("pause-new-run"));
    let env_run = pause_run.env_val("auto_prune_before_final_probe");
    let c_w3 = spawn_cow_follow(&lab, &w3.path, &commits[1], &m1, Some(&env_run));
    pause_run.wait_reached("w3 decided Run and paused before schedule launch");

    // 3) 先放行旧 Backoff：它成功写入 600s 冷却（模拟竞争窗口中旧 Backoff 抢先落盘）。
    pause_backoff.release();
    let r_w2 = wait_follow_json("w2 stale backoff completes", c_w2);
    assert!(r_w2["prune_started"].is_null(), "{r_w2}");
    let after_backoff = read_last_prune(store);
    assert_eq!(
        after_backoff["cooldown_secs"], 600,
        "旧 Backoff 应已写入 600s 冷却：{after_backoff}"
    );

    // 4) 再放行新 Run：不得被旧 Backoff 的冷却挡住，必须启动后台 runner 并真正清掉孤儿。
    pause_run.release();
    let r_w3 = wait_follow_json("w3 new run launches despite stale backoff", c_w3);
    assert_eq!(
        r_w3["prune_started"], true,
        "旧 Backoff 不得挡住同窗口的新 Run：{r_w3}"
    );

    let log_lines = wait_prune_log_count(store, 1, "background runner cleans orphan");
    assert_eq!(log_lines.len(), 1, "只应跑一次后台 runner：{log_lines:?}");
    assert_eq!(log_lines[0]["skipped"], false, "{log_lines:?}");
    assert_eq!(
        log_lines[0]["pruned_tmp"],
        json_val!([".tmp-stale-backoff-race"]),
        "{log_lines:?}"
    );
    assert!(!orphan.exists(), "孤儿目录必须已被后台 runner 清理");
    let after_run = read_last_prune(store);
    assert_eq!(
        after_run["cooldown_secs"], 300,
        "真实清理完成后冷却应重置为 300s：{after_run}"
    );
}

/// 场景二：唯一 runner 占位期内（runner 尚未拿 `.prune.lock`），并发第二个 `Run` 不得重复拉起，
/// 迟到 `Backoff` 也不得写入冷却。
#[test]
fn unique_runner_launch_blocks_duplicate_run_and_stale_backoff_before_runner_locks() {
    if !fuse_or_skip(
        "unique_runner_launch_blocks_duplicate_run_and_stale_backoff_before_runner_locks",
    ) {
        return;
    }
    let lab = Scratch::new("prune-unique-runner");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    let w4 = cow_connect(&lab, &repo, &lab.path("w4"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    lower::build(&repo, store, &commits[0], None).unwrap();
    let _ = std::fs::remove_file(store.join(".prune.log"));
    write_expired_cooldown(store, 1000, 300);
    let initial_stamp = read_last_prune(store);

    let m1 = commit_and_advance_main(&lab, &repo, "uniq1");

    // 1) w2 先扫到 Backoff 并暂停。
    let pause_backoff = PauseGuard::new(lab.path("pause-uniq-backoff"));
    let env_backoff = pause_backoff.env_val("auto_prune_before_backoff_lock");
    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, Some(&env_backoff));
    pause_backoff.wait_reached("w2 paused before backoff lock");

    // 2) 创建孤儿，w3 与 w4 并发扫到 Run；w3 拉起的 runner 停在 `auto_prune_runner_before_lock`。
    let orphan = store.join(".tmp-unique-runner");
    std::fs::create_dir_all(&orphan).unwrap();
    let pause_w3 = PauseGuard::new(lab.path("pause-uniq-w3"));
    let pause_runner = PauseGuard::new(lab.path("pause-uniq-runner"));
    let env_w3 = format!(
        "{},{}",
        pause_w3.env_val("auto_prune_before_final_probe"),
        pause_runner.env_val("auto_prune_runner_before_lock")
    );
    let c_w3 = spawn_cow_follow(&lab, &w3.path, &commits[1], &m1, Some(&env_w3));
    pause_w3.wait_reached("w3 paused before schedule launch");

    let pause_w4 = PauseGuard::new(lab.path("pause-uniq-w4"));
    let env_w4 = pause_w4.env_val("auto_prune_before_final_probe");
    let c_w4 = spawn_cow_follow(&lab, &w4.path, &commits[1], &m1, Some(&env_w4));
    pause_w4.wait_reached("w4 paused before schedule launch");

    // 3) 放行 w3：启动唯一 runner，并等待 runner 卡在取锁前（此时 `.prune.lock` 仍未被持有）。
    pause_w3.release();
    let r_w3 = wait_follow_json("w3 launches unique runner", c_w3);
    assert_eq!(r_w3["prune_started"], true, "{r_w3}");
    pause_runner.wait_reached("detached runner paused before acquiring schedule/prune locks");

    // 4) 在 runner 尚未拿 `.prune.lock` 期间，放行 w4（第二个 Run）和 w2（迟到 Backoff）。
    pause_w4.release();
    let r_w4 = wait_follow_json("w4 suppressed by pending runner", c_w4);
    assert!(
        r_w4["prune_started"].is_null(),
        "已有待启动 runner 时第二个 Run 不得重复拉起：{r_w4}"
    );

    pause_backoff.release();
    let r_w2 = wait_follow_json("w2 stale backoff suppressed by pending runner", c_w2);
    assert!(r_w2["prune_started"].is_null(), "{r_w2}");
    assert_eq!(
        read_last_prune(store),
        initial_stamp,
        "runner 待启动期间迟到 Backoff 不得写入冷却"
    );

    // 5) 放行唯一 runner，验证仅运行 1 次、孤儿被清理且冷却重置为 300s。
    pause_runner.release();
    let log_lines = wait_prune_log_count(store, 1, "unique runner finishes");
    assert_eq!(
        log_lines.len(),
        1,
        "全过程只应启动并记录唯一一个 runner：{log_lines:?}"
    );
    assert_eq!(log_lines[0]["skipped"], false, "{log_lines:?}");
    assert_eq!(
        log_lines[0]["pruned_tmp"],
        json_val!([".tmp-unique-runner"]),
        "{log_lines:?}"
    );
    assert!(!orphan.exists());
    assert_eq!(read_last_prune(store)["cooldown_secs"], 300);
}

/// 场景三（A）：并发探锁（`spawn_auto_prune_if_needed`）与 `prune_auto` 经 `.prune-schedule.lock`
/// 串行化，不依赖 `/proc/locks`，绝不因探锁造成假 `WouldBlock` 漏清。
#[test]
fn concurrent_probes_never_cause_spurious_auto_prune_skip() {
    let lab = Scratch::new("prune-probe-serialize");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "0"]);

    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();

    // 探锁线程用高阈值、7d 宽限期的上下文反复调用 `spawn_auto_prune_if_needed`：
    // 每次都经 `.prune-schedule.lock` 探测 `.prune.lock` 并扫目录返回 `Skip`（不拉子进程）。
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
                let started = lower::spawn_auto_prune_if_needed(&ctx_t, &store_t).unwrap();
                assert!(!started, "高阈值探锁线程不应启动后台清理");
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
                panic!("第 {round} 轮 prune_auto 不应被并发探锁导致假忙跳过");
            });
        assert_eq!(report.pruned, vec![commits[0].clone()], "round={round}");
        assert!(!store.join(&commits[0]).exists(), "round={round}");
    }

    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().unwrap();
    }
}

/// 场景三（B）：runner 启动后尚未接管锁时，手动 `cow prune` 抢先完成并更新冷却，
/// 随后 runner 复核发现真实清理已完成即干净跳过，不覆写手动清理冷却。
#[test]
fn manual_prune_completing_before_pending_runner_makes_runner_skip_cleanly() {
    if !fuse_or_skip("manual_prune_completing_before_pending_runner_makes_runner_skip_cleanly") {
        return;
    }
    let lab = Scratch::new("prune-manual-supersedes");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let _ = std::fs::remove_file(store.join(".prune.log"));

    let orphan = store.join(".tmp-manual-supersedes");
    std::fs::create_dir_all(&orphan).unwrap();
    let m1 = commit_and_advance_main(&lab, &repo, "man1");

    let pause_runner = PauseGuard::new(lab.path("pause-man-runner"));
    let env_runner = pause_runner.env_val("auto_prune_runner_before_lock");
    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, Some(&env_runner));
    let r_w2 = wait_follow_json("w2 spawns runner before manual prune", c_w2);
    assert_eq!(r_w2["prune_started"], true, "{r_w2}");
    pause_runner.wait_reached("pending runner paused before acquiring locks");

    // 手动清理先跑完，清掉孤儿并写入真实清理冷却。
    let manual = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(
        manual["pruned_tmp"],
        json_val!([".tmp-manual-supersedes"]),
        "{manual}"
    );
    let after_manual = read_last_prune(store);
    assert_eq!(after_manual["cooldown_secs"], 300, "{after_manual}");

    // 放行迟到 runner：复核发现真实清理已完成，返回 skipped=true 且不覆写冷却。
    pause_runner.release();
    let log_lines = wait_prune_log_count(store, 1, "superseded runner logs skipped");
    assert_eq!(log_lines.len(), 1, "{log_lines:?}");
    assert_eq!(log_lines[0]["skipped"], true, "{log_lines:?}");
    assert_eq!(
        read_last_prune(store),
        after_manual,
        "迟到 runner 跳过后不得改动手动清理的冷却"
    );
}

/// 场景四：若 runner 在接管锁前意外退出、留下超过租约的 `pending_runner` 占位，
/// 无需 PID 可见性或 `/proc/locks`，后续 `cow follow` 自动恢复拉起并完成清理。
#[test]
fn expired_pending_runner_lease_recovers_without_pid_or_proc_locks() {
    if !fuse_or_skip("expired_pending_runner_lease_recovers_without_pid_or_proc_locks") {
        return;
    }
    let lab = Scratch::new("prune-lease-recover");
    let (repo, commits) = repo_with_commits(&lab, 2);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "1"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    settle_repo(&lab, &repo);
    let store = &w2.store;
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let _ = std::fs::remove_file(store.join(".prune.log"));

    // 写入已过租约的残留占位（模拟旧 runner 在取锁前被强杀）。
    let stale_sched = json_val!({
        "real_prune_gen": 0,
        "state_gen": 1,
        "pending_runner": {
            "real_prune_gen": 0,
            "launched_at_ms": now_unix_ms().saturating_sub(120_000),
            "bypass_backoff": false
        }
    });
    std::fs::write(store.join(".prune-schedule.json"), stale_sched.to_string()).unwrap();

    let orphan = store.join(".tmp-lease-recovery");
    std::fs::create_dir_all(&orphan).unwrap();
    let m1 = commit_and_advance_main(&lab, &repo, "lease1");

    let c_w2 = spawn_cow_follow(&lab, &w2.path, &commits[1], &m1, None);
    let r_w2 = wait_follow_json("w2 recovers after expired pending lease", c_w2);
    assert_eq!(
        r_w2["prune_started"], true,
        "过期占位不得永久阻塞自动清理：{r_w2}"
    );

    let log_lines = wait_prune_log_count(store, 1, "recovered runner cleans orphan");
    assert_eq!(log_lines[0]["skipped"], false, "{log_lines:?}");
    assert_eq!(
        log_lines[0]["pruned_tmp"],
        json_val!([".tmp-lease-recovery"]),
        "{log_lines:?}"
    );
    assert!(!orphan.exists());

    let sched_raw = std::fs::read_to_string(store.join(".prune-schedule.json")).unwrap();
    let sched: Value = serde_json::from_str(&sched_raw).unwrap();
    assert!(sched["pending_runner"].is_null(), "{sched}");
    assert!(
        sched["real_prune_gen"].as_u64().unwrap_or(0) >= 1,
        "{sched}"
    );
}
