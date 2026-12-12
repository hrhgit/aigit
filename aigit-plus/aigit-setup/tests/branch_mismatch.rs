//! 端到端集成测试（发现 3-1）：主分支名不一致与未出生空分支防护。
//!
//! 复现报告中的命令序列：远端 `--initial-branch=main`、机器 1 用 `master` 接入、
//! 机器 2 `git clone` 落到未出生的空 `main` 后运行 `aigit setup --remote origin`——
//! 改后必须在动手前停下，两台机器与远端均不被改动；按提示 `git checkout master` 后一条命令接入。

mod common;

use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::wait_locks_free;
use common::Env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct MultiGuard<'a> {
    envs: Vec<(&'a Env, PathBuf)>,
}

impl<'a> MultiGuard<'a> {
    fn new() -> Self {
        Self { envs: Vec::new() }
    }

    fn track(&mut self, env: &'a Env, repo_dir: PathBuf) {
        self.envs.push((env, repo_dir));
    }

    fn cleanup_now(&self) {
        let mut locks = Vec::new();
        for (env, dir) in &self.envs {
            if dir.join(".git").exists() {
                let _ = env.repo.aigit_raw(dir, &["multi", "uninstall"], &[], None);
                let _ = env
                    .repo
                    .git_try(dir, &["config", "--unset-all", "aigit-multi.remote"]);
                let _ = env
                    .repo
                    .git_try(dir, &["config", "--unset-all", "aigit.onEvent"]);
                let multi_dir = dir.join(".git").join("aigit").join("multi");
                locks.push(multi_dir.join("daemon.lock"));
                locks.push(multi_dir.join("round.lock"));
            }
        }
        if !locks.is_empty() {
            wait_locks_free(&locks, Duration::from_secs(5));
        }
        for (_, dir) in &self.envs {
            let lock_path = dir
                .join(".git")
                .join("aigit")
                .join("multi")
                .join("daemon.lock");
            if fsutil::probe_lock_busy(&lock_path).unwrap_or(false)
                && let Ok(text) = fs::read_to_string(&lock_path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                let _ = platform::kill_pid(pid);
            }
        }
        if !locks.is_empty() {
            wait_locks_free(&locks, Duration::from_secs(3));
        }
    }
}

impl Drop for MultiGuard<'_> {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

fn init_bare_main(env: &Env, name: &str) -> PathBuf {
    let bare = env.repo.root.join(name);
    fs::create_dir_all(&bare).unwrap();
    env.repo
        .git(&bare, &["init", "--bare", "--initial-branch=main", "-q"]);
    bare
}

fn assert_no_multi_daemon_running(repo_dir: &Path) {
    let lock = repo_dir
        .join(".git")
        .join("aigit")
        .join("multi")
        .join("daemon.lock");
    assert!(
        !fsutil::probe_lock_busy(&lock).unwrap_or(false),
        "residual aigit-multi daemon still holding {}",
        lock.display()
    );
}

#[test]
fn report_3_1_master_vs_unborn_main_stops_without_mutating_and_recovers_after_checkout() {
    let m1 = Env::empty("f31-m1");
    m1.link_all_plugins();
    m1.link_multi();
    let m2 = Env::empty("f31-m2");
    m2.link_all_plugins();
    m2.link_multi();

    // 1. 远端按 README 建空裸仓库（HEAD 指向 main）。
    let bare = init_bare_main(&m1, "remote.git");
    let bare_str = bare.to_str().unwrap();

    // 2. 机器 1 用默认 master 分支建仓、提交 a.txt，并运行 aigit setup --remote。
    let m1_repo = m1.repo.root.join("m1-master");
    fs::create_dir_all(&m1_repo).unwrap();
    m1.repo.git(&m1_repo, &["init", "-q", "-b", "master"]);
    m1.repo.write(&m1_repo, "a.txt", "hello from master\n");
    m1.repo.git(&m1_repo, &["add", "-A"]);
    m1.repo.git(&m1_repo, &["commit", "-q", "-m", "initial"]);

    let m2_repo = m2.repo.root.join("m2-clone");
    let mut guard = MultiGuard::new();
    guard.track(&m1, m1_repo.clone());
    guard.track(&m2, m2_repo.clone());

    let r1 = m1.setup_in(
        &m1_repo,
        &["--remote", bare_str, "--machine-name", "m1-master"],
    );
    assert_eq!(r1.code, 0, "m1 setup failed: {} {}", r1.out, r1.err);
    assert_eq!(r1.json["ok"], true);
    // 停掉 m1 常驻便于精准核对“未被改动”，同时检查远端引用与 HEAD。
    let _ = m1.repo.aigit_raw(&m1_repo, &["multi", "stop"], &[], None);
    let remote_refs_before = m1.repo.git(&bare, &["for-each-ref"]);
    assert!(
        remote_refs_before.contains("refs/heads/master")
            && !remote_refs_before.contains("refs/heads/main"),
        "remote should only have master:\n{remote_refs_before}"
    );
    assert_eq!(
        m1.repo.git(&bare, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    let m1_main_before = m1.repo.git(&m1_repo, &["rev-parse", "refs/aigit/main"]);

    // 3. 机器 2 克隆：因为远端 HEAD 指向不存在的 refs/heads/main，落到未出生的空 main。
    m2.repo.git(
        &m2.repo.root,
        &["clone", "-q", bare_str, m2_repo.to_str().unwrap()],
    );
    assert_eq!(
        m2.repo.git(&m2_repo, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    assert_ne!(
        m2.repo
            .git_try(&m2_repo, &["rev-parse", "--verify", "HEAD"])
            .code,
        0,
        "cloned main should be unborn"
    );
    assert!(!m2_repo.join("a.txt").exists());
    let m2_refs_before = m2.repo.git(&m2_repo, &["for-each-ref"]);

    // 4. 机器 2 跑 --dry-run 与正式 setup --remote origin：均必须在动手前停下，不建中心、不造空提交。
    let dry = m2.setup_in(
        &m2_repo,
        &[
            "--remote",
            "origin",
            "--machine-name",
            "m2-clone",
            "--dry-run",
        ],
    );
    assert_eq!(dry.code, 1, "dry-run must block: {} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], false);
    assert_eq!(dry.json["error"], "branch_mismatch", "{}", dry.out);

    let fail = m2.setup_in(
        &m2_repo,
        &["--remote", "origin", "--machine-name", "m2-clone"],
    );
    assert_eq!(
        fail.code, 1,
        "setup must stop on unborn main mismatch: {} {}",
        fail.out, fail.err
    );
    assert_eq!(fail.json["ok"], false, "{}", fail.out);
    assert_eq!(fail.json["changed"], false, "{}", fail.out);
    assert_eq!(fail.json["error"], "branch_mismatch", "{}", fail.out);
    let msg = fail.json["message"].as_str().unwrap_or("");
    let hint = fail.json["hint"].as_str().unwrap_or("");
    assert!(
        msg.contains("main") && msg.contains("master"),
        "message must name both branches: {msg}"
    );
    assert!(
        hint.contains("git checkout master"),
        "hint must give concrete checkout command: {hint}"
    );

    // 5. 核对：机器 2、机器 1 和远端全部未被改动。
    assert!(
        !m2_repo.join(".git").join("aigit").exists(),
        "must not initialize aigit center on m2"
    );
    assert_ne!(
        m2.repo
            .git_try(&m2_repo, &["rev-parse", "--verify", "refs/heads/main"])
            .code,
        0,
        "must not fabricate empty root commit on main"
    );
    assert_eq!(m2.repo.git(&m2_repo, &["for-each-ref"]), m2_refs_before);
    assert_ne!(
        m2.repo
            .git_try(&m2_repo, &["config", "--local", "aigit-setup.role"])
            .code,
        0,
        "must not write aigit-setup config"
    );
    assert_ne!(
        m2.repo
            .git_try(&m2_repo, &["config", "--local", "aigit.machineName"])
            .code,
        0,
        "must not write aigit.machineName"
    );
    assert_eq!(
        m1.repo.git(&bare, &["for-each-ref"]),
        remote_refs_before,
        "remote must remain untouched"
    );
    assert_eq!(
        m1.repo.git(&m1_repo, &["rev-parse", "refs/aigit/main"]),
        m1_main_before,
        "m1 trunk must remain untouched"
    );

    // 6. 照提示切到 master 再重跑：成功接入同一主干，文件齐全且无警报。
    m2.repo.git(&m2_repo, &["checkout", "-q", "master"]);
    assert_eq!(
        fs::read_to_string(m2_repo.join("a.txt")).unwrap(),
        "hello from master\n"
    );
    let ok = m2.setup_in(
        &m2_repo,
        &["--remote", "origin", "--machine-name", "m2-clone"],
    );
    assert_eq!(
        ok.code, 0,
        "m2 setup after checkout failed: {} {}",
        ok.out, ok.err
    );
    assert_eq!(ok.json["ok"], true, "{}", ok.out);

    let st2 = m2.repo.aigit_raw(&m2_repo, &["multi", "status"], &[], None);
    assert_eq!(st2.code, 0, "{} {}", st2.out, st2.err);
    assert_eq!(st2.json["alarms"], serde_json::json!([]), "{}", st2.out);
    assert_eq!(
        st2.json["machines"].as_array().unwrap().len(),
        2,
        "{}",
        st2.out
    );
    assert_eq!(
        m2.repo.git(&m2_repo, &["rev-parse", "refs/aigit/main"]),
        m1_main_before
    );
    let remote_refs_after = m1.repo.git(&bare, &["for-each-ref"]);
    assert!(
        !remote_refs_after.contains("refs/heads/main"),
        "must never create stray refs/heads/main:\n{remote_refs_after}"
    );

    guard.cleanup_now();
    assert_no_multi_daemon_running(&m1_repo);
    assert_no_multi_daemon_running(&m2_repo);
}

#[test]
fn unborn_local_succeeds_only_on_empty_remote_and_blocks_on_nonempty_same_or_other_branch() {
    let env = Env::empty("f31-unborn-matrix");
    env.link_all_plugins();
    env.link_multi();

    let empty_bare = init_bare_main(&env, "empty.git");
    let empty_repo = env.repo.root.join("unborn-empty");
    fs::create_dir_all(&empty_repo).unwrap();
    env.repo.git(&empty_repo, &["init", "-q", "-b", "main"]);

    let mut guard = MultiGuard::new();
    guard.track(&env, empty_repo.clone());

    // 1. 远端完全为空、本机也没提交：照常起头造初始空提交并推上远端 main。
    let ok = env.setup_in(
        &empty_repo,
        &[
            "--remote",
            empty_bare.to_str().unwrap(),
            "--machine-name",
            "starter",
        ],
    );
    assert_eq!(
        ok.code, 0,
        "empty remote should allow unborn start: {} {}",
        ok.out, ok.err
    );
    assert!(
        env.repo
            .git(&empty_bare, &["for-each-ref"])
            .contains("refs/heads/main")
    );

    // 2. 远端已有 main，另一台未出生的空 main（git init 而非 git clone）运行 setup --remote：
    //    停下报 unborn_branch，不建中心、不造空根提交。
    let unborn_same = env.repo.root.join("unborn-same");
    fs::create_dir_all(&unborn_same).unwrap();
    env.repo.git(&unborn_same, &["init", "-q", "-b", "main"]);
    let fail_same = env.setup_in(&unborn_same, &["--remote", empty_bare.to_str().unwrap()]);
    assert_eq!(fail_same.code, 1, "{} {}", fail_same.out, fail_same.err);
    assert_eq!(
        fail_same.json["error"], "unborn_branch",
        "{}",
        fail_same.out
    );
    assert!(!unborn_same.join(".git").join("aigit").exists());
    assert_ne!(
        env.repo
            .git_try(&unborn_same, &["rev-parse", "--verify", "HEAD"])
            .code,
        0
    );

    // 3. 远端已有 main，另一台在已有提交的 master 分支上运行 setup --remote：
    //    动手前停下报 branch_mismatch，不建中心。
    let committed_other = env.repo.root.join("committed-master");
    fs::create_dir_all(&committed_other).unwrap();
    env.repo
        .git(&committed_other, &["init", "-q", "-b", "master"]);
    env.repo.write(&committed_other, "x.txt", "x\n");
    env.repo.git(&committed_other, &["add", "-A"]);
    env.repo
        .git(&committed_other, &["commit", "-q", "-m", "init"]);
    let fail_other = env.setup_in(
        &committed_other,
        &["--remote", empty_bare.to_str().unwrap()],
    );
    assert_eq!(fail_other.code, 1, "{} {}", fail_other.out, fail_other.err);
    assert_eq!(
        fail_other.json["error"], "branch_mismatch",
        "{}",
        fail_other.out
    );
    assert!(!committed_other.join(".git").join("aigit").exists());

    guard.cleanup_now();
    assert_no_multi_daemon_running(&empty_repo);
}
