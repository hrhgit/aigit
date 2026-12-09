//! 下层锁协议与统一清理路径的回归与安全测试（S1–S4、M2、M3、M5、L3、L5）。
//!
//! 每个测试只测一个清晰场景，挂载全部卸载干净，并校验确定性暂停点确实被触发。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{Scratch, aigit, fuse_or_skip, git, git_env as env, parse_json as json, readfs};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

fn repo_with_commits(lab: &Scratch, count: usize) -> (PathBuf, Vec<String>) {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    let mut commits = Vec::new();
    for i in 0..count {
        lab.write("repo/foo.txt", &format!("v{i}\n"));
        lab.write(&format!("repo/f{i}.txt"), &format!("body-{i}\n"));
        git(lab, &repo, &["add", "-A"]);
        git(lab, &repo, &["commit", "-q", "-m", &format!("c{i}")]);
        commits.push(git(lab, &repo, &["rev-parse", "HEAD"]));
    }
    aigit(lab, &repo, &["init"]);
    (repo, commits)
}

fn wait_for_file(path: &Path, what: &str) {
    aigit_plugin_kit::testing::wait_until(what, Duration::from_secs(15), || path.exists());
}

fn set_mtime_ago(path: &Path, secs: u64) {
    let old = SystemTime::now() - Duration::from_secs(secs);
    let times = std::fs::FileTimes::new().set_modified(old);
    std::fs::File::open(path).unwrap().set_times(times).unwrap();
}

/// S1：构建下层从开建 `.tmp-*` 到 `rename` 完成都持 `.locks/.tmp-*.lock` 排他锁，
/// 并发 `cow prune --expire 0` 绝不能经 `dirfd` 删空发布中的下层。
#[test]
fn s1_tmp_build_locked_until_after_rename_cannot_be_wiped_by_prune() {
    let lab = Scratch::new("s1-tmp-lock");
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&lab, &repo, &["init", "-q", "-b", "main"]);
    for i in 0..120 {
        lab.write(&format!("repo/d{}/f{i}.txt", i % 4), &format!("data-{i}\n"));
    }
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "many"]);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    aigit(&lab, &repo, &["init"]);

    let store = lab.path("store");
    let pause_dir = lab.path("pause-s1");
    let mut build_cmd = readfs();
    build_cmd
        .args(["cow", "lower", "--repo"])
        .arg(&repo)
        .arg("--store")
        .arg(&store)
        .args(["--commit", &c0])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            format!("lower_build_before_rename:{}", pause_dir.display()),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = env(&lab, &mut build_cmd).spawn().unwrap();

    wait_for_file(&pause_dir.join("reached"), "lower_build_before_rename");
    let tmps_before: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert_eq!(tmps_before.len(), 1, "暂停时必须存在正在构建的 .tmp-* 目录");

    // 暂停期间运行真实 `cow prune --expire 0`：必须跳过正在持锁构建的 `.tmp-*`。
    let mut prune_cmd = readfs();
    prune_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let prune_out = env(&lab, &mut prune_cmd).output().unwrap();
    assert!(prune_out.status.success(), "{prune_out:?}");
    let prune_json = json(&prune_out);
    assert_eq!(
        prune_json["pruned_tmp"],
        serde_json::json!([]),
        "并发 prune 绝不能动持锁的 .tmp-*：{prune_json}"
    );

    // 放行 `rename`，核对发布后的下层 120 个文件全部完好，且无残留 `.tmp-*` 与 `.tmp-*.lock`。
    std::fs::write(pause_dir.join("go"), "1\n").unwrap();
    let build_out = child.wait_with_output().unwrap();
    assert!(build_out.status.success(), "{build_out:?}");
    let build_json = json(&build_out);
    assert_eq!(build_json["written"], 120, "{build_json}");
    for i in 0..120 {
        let p = store.join(&c0).join(format!("d{}/f{i}.txt", i % 4));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), format!("data-{i}\n"));
    }
    let leftover_tmp: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftover_tmp.is_empty(), "leftover tmp: {leftover_tmp:?}");
}

/// S2：显式 `--old` 不存在（或被并发清理）时 `swap` 必须报错拒绝，绝不能静默剥除白名单复活已删文件。
#[test]
fn s2_swap_rejects_missing_old_instead_of_resurrecting_deleted_file() {
    if !fuse_or_skip("s2_swap_rejects_missing_old_instead_of_resurrecting_deleted_file") {
        return;
    }
    let lab = Scratch::new("s2-old-missing");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let b2 = lower::build(&repo, &store, &commits[2], Some(&commits[0])).unwrap();

    let layer = lab.path("layer");
    let mount = Mount::cow_at(&b0.lower, &layer, lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();
    std::fs::remove_file(mp.join("foo.txt")).unwrap();
    assert!(!mp.join("foo.txt").exists());
    assert_eq!(
        aigit_readfs::changes(&layer).unwrap().deleted,
        vec!["foo.txt"]
    );

    // 传入不存在的 `--old`（模拟已被 `prune` 删掉的 `commits[1]`）：必须拒绝，不复活 `foo.txt`。
    let missing_old = store.join(&commits[1]);
    let err = aigit_readfs::swap(
        &layer,
        &b2.lower,
        Some(&missing_old),
        &[PathBuf::from("foo.txt")],
    )
    .unwrap_err();
    assert_eq!(err.code, "io", "{}", err.message);
    assert!(!mp.join("foo.txt").exists(), "已删文件绝不能被复活");
    assert_eq!(
        aigit_readfs::changes(&layer).unwrap().deleted,
        vec!["foo.txt"]
    );
    mount.unmount().unwrap();
}

/// S3-1：`prune_one` 拿到排他锁后必须复检引用，防止锁外采完引用后另一离线工作树切到该下层被误删。
#[test]
fn s3_prune_rechecks_refs_under_exclusive_lock_preventing_toctou() {
    if !fuse_or_skip("s3_prune_rechecks_refs_under_exclusive_lock_preventing_toctou") {
        return;
    }
    let lab = Scratch::new("s3-toctou");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let _b2 = lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

    // 建一个未挂工作树，初始指向 commits[0]。
    let wt_layer = lab.path("wt-layer");
    let mut init_cmd = readfs();
    init_cmd
        .args(["cow", "init", "--repo"])
        .arg(&repo)
        .arg("--layer")
        .arg(&wt_layer)
        .arg("--store")
        .arg(&store)
        .args(["--commit", &commits[0], "--branch", "aigit/wt-toctou"]);
    assert!(env(&lab, &mut init_cmd).output().unwrap().status.success());

    // 启动 `cow prune --expire 0`，在初次 `collect_refs` 之后暂停。
    let pause_dir = lab.path("pause-s3");
    let mut prune_cmd = readfs();
    prune_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            format!("prune_after_collect_refs:{}", pause_dir.display()),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = env(&lab, &mut prune_cmd).spawn().unwrap();
    wait_for_file(&pause_dir.join("reached"), "prune_after_collect_refs");

    // 暂停窗口内离线 `cow swap` 把未挂工作树切到 `commits[1]`（初次 collect_refs 时无引用）。
    aigit_readfs::swap(
        &wt_layer,
        &b1.lower,
        Some(&b0.lower),
        &[PathBuf::from("foo.txt"), PathBuf::from("f1.txt")],
    )
    .unwrap();

    std::fs::write(pause_dir.join("go"), "1\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let res = json(&out);
    assert!(
        b1.lower.is_dir(),
        "锁内复检后必须保留工作树刚切过去的 commits[1]：{res}"
    );
    assert!(
        !res["pruned"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(commits[1].as_str())),
        "{res}"
    );
}

/// S3-2 & S3-4：挂载立即刷新 `last_used`、挂载期间定期刷新 `last_used`、无权限建锁时不放行而报错。
#[test]
fn s3_mount_touches_last_used_and_refuses_unwritable_lock_dir() {
    if !fuse_or_skip("s3_mount_touches_last_used_and_refuses_unwritable_lock_dir") {
        return;
    }
    let lab = Scratch::new("s3-touch-perm");
    let (repo, commits) = repo_with_commits(&lab, 2);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let _b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();

    // 把 commits[0] 的目录和锁文件拨到 48 小时前。
    let lock0 = store.join(".locks").join(format!("{}.lock", commits[0]));
    set_mtime_ago(&b0.lower, 48 * 3600);
    set_mtime_ago(&lock0, 48 * 3600);

    // 挂上 `cow mount`（带短刷新周期），再强杀：即使没走 Drop，挂载时和挂载期间已刷新锁时间。
    let layer = lab.path("standalone");
    let mp = lab.path("mp");
    let mut child = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(&b0.lower)
        .arg("--layer")
        .arg(&layer)
        .arg("--mountpoint")
        .arg(&mp)
        .env("AIGIT_READFS_TOUCH_INTERVAL_MS", "50")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");

    // 挂载立刻刷新了 mtime；人为再把锁 mtime 拨回 48h 前，验证挂载期间心跳会再次刷新它。
    let age_after_mount = SystemTime::now()
        .duration_since(std::fs::metadata(&lock0).unwrap().modified().unwrap())
        .unwrap_or_default();
    assert!(
        age_after_mount < Duration::from_secs(60),
        "age={age_after_mount:?}"
    );
    set_mtime_ago(&lock0, 48 * 3600);
    aigit_plugin_kit::testing::wait_until("periodic mount touch", Duration::from_secs(5), || {
        std::fs::metadata(&lock0)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < Duration::from_secs(60))
    });

    // SIGKILL 后跑 `cow prune --expire 1h`：因锁 mtime 刚被刷新，宽限期生效不删。
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = aigit_readfs::clean_mountpoint(&mp);
    let mut prune_cmd = readfs();
    prune_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "1h"]);
    let out = env(&lab, &mut prune_cmd).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(b0.lower.is_dir(), "SIGKILL 后应受刷新过的宽限期保护");

    // S3-4：只读 `.locks` 目录（无写权限）挂载必须报错，绝不能静默无锁放行。
    let ro_store = lab.path("ro-store");
    let ro_b = lower::build(&repo, &ro_store, &commits[0], None).unwrap();
    let ro_locks = ro_store.join(".locks");
    std::fs::remove_dir_all(&ro_locks).unwrap();
    std::fs::set_permissions(&ro_store, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mount_res = Mount::cow_at(&ro_b.lower, lab.path("ro-layer"), lab.path("ro-mp"));
    std::fs::set_permissions(&ro_store, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        mount_res.is_err(),
        "无权建锁时必须报错拒绝挂载，不能静默无锁放行"
    );
}

/// S4：仓外 `--store` 无 `--repo` 拒绝降级；缺失 `--layer` 报错；`worktrees` 不可读中止清理；`--no-repo` 显式放行。
#[test]
fn s4_prune_refuses_incomplete_roots_and_supports_explicit_no_repo() {
    let lab = Scratch::new("s4-roots");
    let (repo, commits) = repo_with_commits(&lab, 2);
    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();

    // 1. 仓外跑 `cow prune --store <store> --expire 0`：必须报错且主干下层完好。
    let outside = lab.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let mut cmd = readfs();
    cmd.current_dir(&outside)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(!out.status.success(), "仓外缺 --repo 必须拒绝：{out:?}");
    assert_eq!(json(&out)["error"], "not_a_repo");
    assert!(store.join(&commits[1]).is_dir(), "主干下层绝不能被删");

    // 2. 传不存在的 `--layer`：必须报错中止。
    let mut bad_layer = readfs();
    bad_layer
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0", "--layer"])
        .arg(lab.path("no-such-layer"));
    let out = env(&lab, &mut bad_layer).output().unwrap();
    assert!(!out.status.success(), "缺失 --layer 必须报错：{out:?}");
    assert!(store.join(&commits[0]).is_dir());

    // 3. `worktrees` 目录不可读：必须报错中止，绝不静默当成“没有工作树”。
    let wt_dir = repo.join(".git").join("worktrees");
    std::fs::create_dir_all(&wt_dir).unwrap();
    std::fs::set_permissions(&wt_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut unreadable = readfs();
    unreadable
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let out = env(&lab, &mut unreadable).output().unwrap();
    std::fs::set_permissions(&wt_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !out.status.success(),
        "worktrees 不可读必须中止清理：{out:?}"
    );
    assert!(store.join(&commits[0]).is_dir());

    // 4. 显式 `--no-repo` 可清理独立库。
    let mut no_repo = readfs();
    no_repo
        .current_dir(&outside)
        .args(["cow", "prune", "--no-repo", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let out = env(&lab, &mut no_repo).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(json(&out)["pruned"].as_array().unwrap().len(), 2);
}

/// M2：缺失锁文件的历史旧下层，`--dry-run` 与实跑一致，不会因建新锁被续命。
#[test]
fn m2_legacy_lower_without_lock_is_not_rejuvenated_and_matches_dry_run() {
    let lab = Scratch::new("m2-legacy-lock");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

    let lock0 = store.join(".locks").join(format!("{}.lock", commits[0]));
    let lock1 = store.join(".locks").join(format!("{}.lock", commits[1]));
    let _ = std::fs::remove_file(&lock0);
    let _ = std::fs::remove_file(&lock1);
    set_mtime_ago(&store.join(&commits[0]), 48 * 3600);
    set_mtime_ago(&store.join(&commits[1]), 2 * 3600);

    // `--dry-run --expire 24h` 报告删 c0、保留 c1，且不建锁文件。
    let mut dry_cmd = readfs();
    dry_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "24h", "--dry-run"]);
    let dry = json(&env(&lab, &mut dry_cmd).output().unwrap());
    assert_eq!(dry["pruned"], serde_json::json!([commits[0]]), "{dry}");
    assert!(!lock0.exists() && !lock1.exists(), "dry-run 不应写盘建锁");

    // 实跑 `--expire 24h` 与 dry-run 一致：删 c0、保留 c1 且不为 c1 续命建新锁。
    let mut real_cmd = readfs();
    real_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "24h"]);
    let real = json(&env(&lab, &mut real_cmd).output().unwrap());
    assert_eq!(real["pruned"], serde_json::json!([commits[0]]), "{real}");
    assert!(!store.join(&commits[0]).exists());
    assert!(store.join(&commits[1]).is_dir());
    assert!(!lock1.exists(), "保留的旧下层不应留下新锁文件污染 mtime");

    // 紧接着 `--expire 1h` 应立刻能删掉 2h 前的 c1（没被上一次实跑续命）。
    let mut real2_cmd = readfs();
    real2_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "1h"]);
    let real2 = json(&env(&lab, &mut real2_cmd).output().unwrap());
    assert_eq!(real2["pruned"], serde_json::json!([commits[1]]), "{real2}");
}

/// M3：两个 `cow prune` 并发不互抢 `.trash-*`，全部返回成功且零残余。
#[test]
fn m3_concurrent_prunes_serialize_cleanly_without_trash_race() {
    let lab = Scratch::new("m3-concurrent-prune");
    let (repo, commits) = repo_with_commits(&lab, 4);
    let store = lab.path("store");
    let mut prev: Option<&str> = None;
    for c in &commits {
        lower::build(&repo, &store, c, prev).unwrap();
        prev = Some(c.as_str());
    }

    let pause_dir = lab.path("pause-m3");
    let mut p1_cmd = readfs();
    p1_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            format!("prune_before_trash_remove:{}", pause_dir.display()),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let p1 = env(&lab, &mut p1_cmd).spawn().unwrap();
    wait_for_file(&pause_dir.join("reached"), "prune_before_trash_remove");

    // 第二个并发 `cow prune` 在 `.prune.lock` 上等待，不会抢 `.trash-*`。
    let mut p2_cmd = readfs();
    p2_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let p2 = env(&lab, &mut p2_cmd).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    std::fs::write(pause_dir.join("go"), "1\n").unwrap();
    let out1 = p1.wait_with_output().unwrap();
    let out2 = p2.wait_with_output().unwrap();
    assert!(out1.status.success(), "p1 failed: {out1:?}");
    assert!(out2.status.success(), "p2 failed: {out2:?}");
    assert!(store.join(commits.last().unwrap()).is_dir());
    let leftover: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(".trash-") || n.starts_with(".tmp-")
        })
        .collect();
    assert!(leftover.is_empty(), "leftover trash/tmp: {leftover:?}");
}

/// M5 & 默认值：`aigit.cowPruneExpire` 非法报 `"config"`；支持 `never`；默认宽限期 7 天；
/// 触发与删除同口径（未过期份数超阈值不删且拉长冷却）。
#[test]
fn m5_unified_config_errors_never_and_same_criterion_backoff() {
    assert_eq!(lower::DEFAULT_EXPIRE_SECS, 7 * 24 * 3600);
    let lab = Scratch::new("m5-config-backoff");
    let (repo, commits) = repo_with_commits(&lab, 5);
    let store = lab.path("store");
    let mut prev: Option<&str> = None;
    for c in &commits {
        lower::build(&repo, &store, c, prev).unwrap();
        prev = Some(c.as_str());
    }

    // 1. 非法 `aigit.cowPruneExpire` 报 `"config"`（不报 `"usage"`）。
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "bogus"]);
    let mut bad_cfg = readfs();
    bad_cfg
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store);
    let out = env(&lab, &mut bad_cfg).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(json(&out)["error"], "config", "{out:?}");

    // 2. `never` 不删提交下层（`expire_secs: null`），但仍清理孤儿 `.tmp-*`。
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "never"]);
    std::fs::create_dir_all(store.join(".tmp-orphan-1")).unwrap();
    let mut never_cmd = readfs();
    never_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store);
    let never_res = json(&env(&lab, &mut never_cmd).output().unwrap());
    assert_eq!(never_res["expire_secs"], Value::Null, "{never_res}");
    assert_eq!(never_res["pruned"], serde_json::json!([]), "{never_res}");
    assert_eq!(
        never_res["pruned_tmp"],
        serde_json::json!([".tmp-orphan-1"]),
        "{never_res}"
    );

    // 3. 触发与删除同口径：设阈值 2、宽限期 7d（5 份都未过期），`cow prune --auto` 跳过并拉长冷却。
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "7d"]);
    git(&lab, &repo, &["config", "aigit.cowAutoPrune", "2"]);
    let _ = std::fs::remove_file(store.join(".last-prune"));
    let mut auto_cmd = readfs();
    auto_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--auto", "--store"])
        .arg(&store);
    let auto_res = json(&env(&lab, &mut auto_cmd).output().unwrap());
    assert_eq!(auto_res["skipped"], true, "{auto_res}");
    assert!(
        store.join(".last-prune").is_file(),
        "未过期跳过时应写冷却戳"
    );
    for c in &commits {
        assert!(store.join(c).is_dir());
    }
}

/// L3 & L5：挂载非提交号普通目录不在 `.locks/` 留孤儿锁；流式 `cat-file --batch` 正确构建大文件。
#[test]
fn l3_no_dangling_non_commit_lock_and_l5_streaming_large_blob() {
    if !fuse_or_skip("l3_no_dangling_non_commit_lock_and_l5_streaming_large_blob") {
        return;
    }
    let lab = Scratch::new("l3-l5");
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&lab, &repo, &["init", "-q", "-b", "main"]);
    let big: Vec<u8> = (0..(4 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(repo.join("big.bin"), &big).unwrap();
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "big"]);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);

    let store = lab.path("store");
    let built = lower::build(&repo, &store, &c0, None).unwrap();
    assert_eq!(std::fs::read(built.lower.join("big.bin")).unwrap(), big);

    // 在 store 下放非提交目录 `notes` 并挂载，卸载后 `.locks/notes.lock` 绝不存在。
    let notes = store.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("n.txt"), "hi\n").unwrap();
    let mount = Mount::cow_at(&notes, lab.path("notes-layer"), lab.path("notes-mp")).unwrap();
    assert_eq!(
        std::fs::read_to_string(mount.mountpoint().join("n.txt")).unwrap(),
        "hi\n"
    );
    mount.unmount().unwrap();
    assert!(!store.join(".locks/notes.lock").exists());
}
