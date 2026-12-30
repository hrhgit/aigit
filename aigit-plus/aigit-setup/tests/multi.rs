//! 端到端集成测试：`aigit setup --remote`、`--machine-name`、重跑幂等、`--dry-run`、
//! 缺 `aigit-multi` 报错不降级、`origin` 地址冲突不覆盖、以及 `--check` 核对 `aigit-multi` 登记与版本一致性。

use crate::common::Env;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform;
use aigit_test_kit::wait_locks_free;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

/// 守卫：无论断言成败，退出测试时都先 `aigit multi uninstall` 并确认不留任何 `aigit-multi` 常驻进程或锁。
pub struct MultiGuard<'a> {
    envs: Vec<(&'a Env, PathBuf)>,
}

impl<'a> MultiGuard<'a> {
    pub fn new() -> Self {
        Self { envs: Vec::new() }
    }

    pub fn track(&mut self, env: &'a Env, repo_dir: PathBuf) {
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

pub fn init_bare_remote(env: &Env, name: &str) -> PathBuf {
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
fn two_machines_one_command_onboarding_rerun_and_check() {
    let m1 = Env::new("multi-m1");
    m1.link_multi();
    let m2 = Env::empty("multi-m2");
    m2.link_all_plugins();
    m2.link_multi();

    let bare = init_bare_remote(&m1, "remote.git");
    let bare_str = bare.to_str().unwrap();

    let m2_repo = m2.repo.root.join("cloned");
    let mut guard = MultiGuard::new();
    guard.track(&m1, m1.repo.repo.clone());
    guard.track(&m2, m2_repo.clone());

    // 1. 机器 1：直接传裸仓库路径，不传 --machine-name（沿用默认主机名并在输出里说明怎么改）。
    let r1 = m1.setup(&["--remote", bare_str]);
    assert_eq!(r1.code, 0, "m1 setup failed: {} {}", r1.out, r1.err);
    assert_eq!(r1.json["ok"], true, "{}", r1.out);
    assert_eq!(r1.json["changed"], true, "{}", r1.out);
    assert_eq!(r1.json["remote"], "origin", "{}", r1.out);
    assert_eq!(step_status(&r1.json, "init"), Some("done"));
    assert_eq!(step_status(&r1.json, "remote"), Some("done"));
    assert_eq!(step_status(&r1.json, "multi"), Some("done"));
    assert_eq!(
        m1.repo.git(&m1.repo.repo, &["remote", "get-url", "origin"]),
        bare_str
    );
    let m1_notices = r1.json["notices"].as_array().unwrap();
    assert!(
        m1_notices.iter().any(|n| n
            .as_str()
            .is_some_and(|s| s.contains("本机名：") && s.contains("aigit.machineName"))),
        "m1 should print machine name notice: {m1_notices:?}"
    );

    // 2. 机器 1 重跑同一命令：幂等无改动，全部跳过。
    let r1_again = m1.setup(&["--remote", bare_str]);
    assert_eq!(r1_again.code, 0, "{} {}", r1_again.out, r1_again.err);
    assert_eq!(r1_again.json["ok"], true);
    assert_eq!(r1_again.json["changed"], false, "{}", r1_again.out);
    for step in r1_again.json["steps"].as_array().unwrap() {
        assert_eq!(step["status"], "skip", "m1 rerun step not skipped: {step}");
    }

    // 3. 机器 2：git clone 后一条命令 setup --remote origin --machine-name m2。
    m2.repo.git(
        &m2.repo.root,
        &["clone", "-q", bare_str, m2_repo.to_str().unwrap()],
    );
    let r2 = m2.setup_in(&m2_repo, &["--remote", "origin", "--machine-name", "m2"]);
    assert_eq!(r2.code, 0, "m2 setup failed: {} {}", r2.out, r2.err);
    assert_eq!(r2.json["ok"], true, "{}", r2.out);
    assert_eq!(r2.json["changed"], true, "{}", r2.out);
    assert_eq!(r2.json["remote"], "origin", "{}", r2.out);
    assert_eq!(r2.json["machine_name"], "m2", "{}", r2.out);
    assert_eq!(step_status(&r2.json, "init"), Some("done"));
    assert_eq!(step_status(&r2.json, "machine-name"), Some("done"));
    assert_eq!(step_status(&r2.json, "multi"), Some("done"));
    assert_eq!(
        m2.repo
            .git(&m2_repo, &["config", "--local", "aigit.machineName"]),
        "m2"
    );

    // 4. 机器 2 重跑：幂等无改动，全部跳过。
    let r2_again = m2.setup_in(&m2_repo, &["--remote", "origin", "--machine-name", "m2"]);
    assert_eq!(r2_again.code, 0, "{} {}", r2_again.out, r2_again.err);
    assert_eq!(r2_again.json["changed"], false, "{}", r2_again.out);
    for step in r2_again.json["steps"].as_array().unwrap() {
        assert_eq!(step["status"], "skip", "m2 rerun step not skipped: {step}");
    }

    // 5. 机器 1 跑一轮拉下机器 2 的现状单，然后核对两边 aigit multi status --json。
    let run1 = m1
        .repo
        .aigit_raw(&m1.repo.repo, &["multi", "run", "--once"], &[], None);
    assert_eq!(
        run1.code, 0,
        "m1 multi run --once: {} {}",
        run1.out, run1.err
    );

    for (label, env, dir) in [("m1", &m1, &m1.repo.repo), ("m2", &m2, &m2_repo)] {
        let st = env.repo.aigit_raw(dir, &["multi", "status"], &[], None);
        assert_eq!(st.code, 0, "{label} multi status: {} {}", st.out, st.err);
        assert_eq!(st.json["ok"], true, "{label}: {}", st.out);
        assert_eq!(st.json["installed"], true, "{label}: {}", st.out);
        assert_eq!(st.json["remote"], "origin", "{label}: {}", st.out);
        let machines = st.json["machines"].as_array().unwrap();
        assert_eq!(
            machines.len(),
            2,
            "{label} should see 2 machines: {}",
            st.out
        );
        assert!(
            machines.iter().any(|m| m["name"] == "m2"),
            "{label} missing m2 in machines: {machines:?}"
        );
        let alarms = st.json["alarms"].as_array().unwrap();
        assert!(
            !alarms.iter().any(|a| a["kind"] == "merge_rules"),
            "{label} unexpected merge_rules alarm: {alarms:?}"
        );
        assert!(alarms.is_empty(), "{label} unexpected alarms: {alarms:?}");
    }

    // 6. --check 管上 multi：已接多机时核对登记与版本一致性；缺登记点能检出并靠重跑修回。
    let chk = m2.setup_in(&m2_repo, &["--check"]);
    assert_eq!(chk.code, 0, "m2 check failed: {} {}", chk.out, chk.err);
    assert_eq!(chk.json["ok"], true, "{}", chk.out);
    assert_eq!(chk.json["versions"]["consistent"], true, "{}", chk.out);
    let multi_chk = chk.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "multi")
        .unwrap_or_else(|| panic!("multi missing from --check plugins: {}", chk.out));
    assert_eq!(multi_chk["ok"], true, "{multi_chk}");
    assert_eq!(multi_chk["registered"], true, "{multi_chk}");
    assert!(
        chk.json["versions"]["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["program"] == "aigit-multi"),
        "aigit-multi missing from versions.plugins: {}",
        chk.out
    );

    // 故意撤掉 multi 在 aigit.onEvent 的登记，--check 必须失败并指出。
    m2.repo.git(
        &m2_repo,
        &[
            "config",
            "--local",
            "--unset-all",
            "--fixed-value",
            "aigit.onEvent",
            "multi",
        ],
    );
    let chk_bad = m2.setup_in(&m2_repo, &["--check"]);
    assert_eq!(chk_bad.code, 1, "check should fail: {}", chk_bad.out);
    assert_eq!(chk_bad.json["ok"], false);
    let bad_multi = chk_bad.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "multi")
        .unwrap();
    assert_eq!(bad_multi["ok"], false, "{bad_multi}");
    assert_eq!(bad_multi["registered"], false, "{bad_multi}");

    // 重跑 setup --remote origin 补齐登记，--check 恢复通过。
    let repair = m2.setup_in(&m2_repo, &["--remote", "origin"]);
    assert_eq!(repair.code, 0, "{} {}", repair.out, repair.err);
    assert_eq!(step_status(&repair.json, "multi"), Some("done"));
    assert_eq!(m2.setup_in(&m2_repo, &["--check"]).code, 0);

    // 7. 显式收尾并验证不留任何常驻进程。
    guard.cleanup_now();
    assert_no_multi_daemon_running(&m1.repo.repo);
    assert_no_multi_daemon_running(&m2_repo);
}

#[test]
fn dry_run_lists_remote_machine_name_and_multi_without_mutating() {
    let env = Env::new("multi-dryrun");
    env.link_multi();
    let bare = init_bare_remote(&env, "remote.git");
    let bare_str = bare.to_str().unwrap();

    let dry = env.setup(&["--remote", bare_str, "--machine-name", "box-1", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true, "{}", dry.out);
    assert_eq!(dry.json["mode"], "dry_run");
    assert_eq!(dry.json["changed"], false);
    assert_eq!(dry.json["remote"], "origin");
    assert_eq!(dry.json["machine_name"], "box-1");
    assert_eq!(step_status(&dry.json, "init"), Some("planned"));
    assert_eq!(step_status(&dry.json, "remote"), Some("planned"));
    assert_eq!(step_status(&dry.json, "machine-name"), Some("planned"));
    assert_eq!(step_status(&dry.json, "multi"), Some("planned"));

    let remote_step = dry.json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "remote")
        .unwrap();
    assert!(
        remote_step["command"]
            .as_str()
            .unwrap()
            .contains("git remote add origin"),
        "{remote_step}"
    );

    // 严禁产生任何副作用：不建中心、不加远端、不写机器名、不写配置、不推裸仓库。
    assert!(!env.repo.data_dir().exists(), "dry-run created .git/aigit");
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["remote", "get-url", "origin"])
            .code,
        0,
        "dry-run added remote origin"
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--local", "aigit.machineName"])
            .code,
        0,
        "dry-run wrote aigit.machineName"
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--local", "aigit-setup.role"])
            .code,
        0,
        "dry-run wrote aigit-setup.role"
    );
    assert_eq!(
        env.repo.git(&bare, &["for-each-ref"]),
        "",
        "dry-run touched bare remote"
    );
}

#[test]
fn missing_multi_binary_fails_without_degrading_to_local() {
    let env = Env::new("missing-multi");
    // 故意不调用 env.link_multi()，模拟普通（打包时用了 --without-multi）安装包。
    let bare = init_bare_remote(&env, "remote.git");
    let bare_str = bare.to_str().unwrap();

    // 1. 真实运行：立即报错，说明换成带多机插件的包重装，且绝不把仓库初始化成单机。
    let fail = env.setup(&["--remote", bare_str, "--machine-name", "m1"]);
    assert_eq!(fail.code, 1, "expected failure: {}", fail.out);
    assert_eq!(fail.json["ok"], false, "{}", fail.out);
    assert_eq!(fail.json["changed"], false, "{}", fail.out);
    assert_eq!(fail.json["failed_step"], "multi", "{}", fail.out);
    assert_eq!(fail.json["error"], "plugin_not_found", "{}", fail.out);
    let msg = fail.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("多机插件"),
        "message should name the missing plugin: {msg}"
    );
    assert!(
        !env.repo.data_dir().exists(),
        "must not initialize local center when aigit-multi is missing"
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["remote", "get-url", "origin"])
            .code,
        0,
        "must not add origin when aigit-multi is missing"
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--local", "aigit-setup.role"])
            .code,
        0,
        "must not write setup config when aigit-multi is missing"
    );

    // 2. --dry-run 同样标 blocked 并退出 1，不改仓库。
    let dry = env.setup(&["--remote", bare_str, "--dry-run"]);
    assert_eq!(dry.code, 1, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], false);
    assert_eq!(dry.json["failed_step"], "multi");
    assert_eq!(step_status(&dry.json, "multi"), Some("blocked"));
    assert!(!env.repo.data_dir().exists());
}

#[test]
fn origin_conflict_missing_remote_and_bad_machine_name_stop_cleanly() {
    let env = Env::new("remote-errors");
    env.link_multi();
    let bare = init_bare_remote(&env, "remote.git");
    let other = init_bare_remote(&env, "other.git");

    // 1. 不存在的远端名（非地址）：停下报 remote_not_found，不改仓库。
    let missing = env.setup(&["--remote", "no-such-remote"]);
    assert_eq!(missing.code, 1, "{} {}", missing.out, missing.err);
    assert_eq!(missing.json["failed_step"], "remote");
    assert_eq!(missing.json["error"], "remote_not_found");
    assert!(!env.repo.data_dir().exists());

    // 2. origin 已存在且地址不同：停下报 remote_conflict，绝不覆盖 origin，也不建中心。
    env.repo.git(
        &env.repo.repo,
        &["remote", "add", "origin", other.to_str().unwrap()],
    );
    let conflict = env.setup(&["--remote", bare.to_str().unwrap()]);
    assert_eq!(conflict.code, 1, "{} {}", conflict.out, conflict.err);
    assert_eq!(conflict.json["ok"], false);
    assert_eq!(conflict.json["changed"], false);
    assert_eq!(conflict.json["failed_step"], "remote");
    assert_eq!(conflict.json["error"], "remote_conflict");
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["remote", "get-url", "origin"]),
        other.to_str().unwrap(),
        "origin URL must not be overwritten"
    );
    assert!(!env.repo.data_dir().exists());

    // 3. 非法 --machine-name（空串或含换行）：报 bad_name，不改仓库。
    for bad in ["", "   ", "bad\nname"] {
        let out = env.setup(&["--machine-name", bad]);
        assert_ne!(out.code, 0, "{bad:?}: {}", out.out);
        assert_eq!(out.json["error"], "bad_name", "{bad:?}: {}", out.out);
        assert!(!env.repo.data_dir().exists());
    }
}

#[test]
fn check_skips_multi_on_local_repo_and_flags_multi_version_mismatch() {
    let env = Env::new("multi-ver-check");
    env.link_multi();
    let bare = init_bare_remote(&env, "remote.git");
    let mut guard = MultiGuard::new();
    guard.track(&env, env.repo.repo.clone());

    // 1. 没接多机的单机仓库：--check 不列出 multi，也不报任何 multi 问题。
    assert_eq!(env.setup(&[]).code, 0);
    let chk_local = env.setup(&["--check"]);
    assert_eq!(chk_local.code, 0, "{} {}", chk_local.out, chk_local.err);
    assert!(
        !chk_local.json["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "multi"),
        "local repo --check should not include multi: {}",
        chk_local.out
    );
    assert!(
        !chk_local.json["versions"]["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["program"] == "aigit-multi"),
        "local repo --check should not include aigit-multi version: {}",
        chk_local.out
    );

    // 2. 接上多机后，把 bin_dir/aigit-multi 替换成假脚本（返回不一致版本 9.9.9），--check 必须报版本不一致。
    let r = env.setup(&["--remote", bare.to_str().unwrap()]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(env.setup(&["--check"]).code, 0);

    env.remove_bin("aigit-multi");
    env.write_bin(
        "aigit-multi",
        r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
  printf '{"ok":true,"name":"aigit-multi","version":"9.9.9"}\n'
  exit 0
fi
if [ "${1:-}" = "status" ]; then
  printf '{"ok":true,"installed":true,"remote":"origin","alarms":[],"held":[]}\n'
  exit 0
fi
exit 1
"#,
    );
    // 清理可能记录着旧二进制路径的 aigit.multi.registered，让 check 从 PATH 查到假脚本。
    let _ = env.repo.git_try(
        &env.repo.repo,
        &["config", "--local", "--unset-all", "aigit.multi.registered"],
    );
    let chk_mismatch = env.setup(&["--check"]);
    assert_eq!(
        chk_mismatch.code, 1,
        "multi version mismatch must fail check: {}",
        chk_mismatch.out
    );
    assert_eq!(chk_mismatch.json["ok"], false);
    assert_eq!(chk_mismatch.json["versions"]["consistent"], false);
    assert!(
        chk_mismatch.json["versions"]["mismatches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["program"] == "aigit-multi" && m["version"] == "9.9.9"),
        "expected aigit-multi mismatch: {}",
        chk_mismatch.out
    );

    // 恢复真实 aigit-multi 后检查通过并干净卸载。
    env.remove_bin("aigit-multi");
    env.link_multi();
    let chk_ok = env.setup(&["--check"]);
    assert_eq!(chk_ok.code, 0, "{} {}", chk_ok.out, chk_ok.err);
    assert_eq!(chk_ok.json["versions"]["consistent"], true);

    guard.cleanup_now();
    assert_no_multi_daemon_running(&env.repo.repo);
}

#[test]
fn main_only_applies_before_the_first_push_and_survives_a_setup_refresh() {
    let m = Env::new("multi-main-only");
    m.link_multi();
    let bare = init_bare_remote(&m, "only.git");
    let mut guard = MultiGuard::new();
    guard.track(&m, m.repo.repo.clone());
    let args = [
        "--remote",
        bare.to_str().unwrap(),
        "--main-only",
        "--notify",
    ];
    // 订阅默认开着，关过的用 --notify 打开。
    m.repo.config("aigit-multi.notify", "false");
    let dry = m.setup(&[&args[..], &["--dry-run"]].concat());
    assert_eq!(dry.code, 0, "{}", dry.out);
    assert!(dry.out.contains("--main-only"));
    for params in [
        &args[..],
        &["--remote", "origin", "--machine-name", "renamed"][..],
    ] {
        let result = m.setup(params);
        assert_eq!(result.code, 0, "{} {}", result.out, result.err);
        assert_eq!(
            m.repo.git(&bare, &["for-each-ref", "--format=%(refname)"]),
            "refs/heads/main"
        );
        assert_eq!(
            m.repo
                .git(&m.repo.repo, &["config", "aigit-multi.versions"]),
            "false"
        );
        assert_eq!(
            m.repo.git(&m.repo.repo, &["config", "aigit-multi.notify"]),
            "true"
        );
    }
    let extra = init_bare_remote(&m, "peer.git");
    m.repo.git(
        &m.repo.repo,
        &["remote", "add", "peer", extra.to_str().unwrap()],
    );
    let blocked = m.setup(&["--remote", "origin", "--also", "peer"]);
    assert_ne!(blocked.code, 0, "{blocked:?}");
    assert_eq!(
        m.repo.git(&bare, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main"
    );
    let preview = m.setup(&[
        "--remote",
        "origin",
        "--also",
        "peer",
        "--no-drafts",
        "--dry-run",
    ]);
    assert_eq!(preview.code, 0, "{preview:?}");
    assert!(preview.out.contains("--no-drafts"));
    assert_eq!(
        m.repo
            .git(&m.repo.repo, &["config", "aigit-multi.versions"]),
        "false"
    );
    m.remove_bin("aigit-versions");
    for _ in 0..2 {
        let facts = m.setup(&["--remote", "origin", "--also", "peer", "--no-drafts"]);
        assert_eq!(facts.code, 0, "{facts:?}");
        assert_eq!(
            m.repo.git(&m.repo.repo, &["config", "aigit-multi.drafts"]),
            "off"
        );
        assert_eq!(
            m.repo
                .git(&m.repo.repo, &["config", "--get-all", "aigit-multi.also"]),
            "peer"
        );
        let refs = m.repo.git(&bare, &["for-each-ref", "--format=%(refname)"]);
        assert!(refs.contains("refs/aigit/machines/"), "{refs}");
        assert!(!refs.contains("refs/aigit/v/"), "{refs}");
    }
    m.link_multi();
    let all = m.setup(&["--remote", "origin", "--drafts"]);
    assert_eq!(all.code, 0, "{all:?}");
    assert_eq!(
        m.repo.git(&m.repo.repo, &["config", "aigit-multi.drafts"]),
        "v1:versions"
    );
}
