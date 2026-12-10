//! 下层锁协议、手动与自动清理（`cow prune` / `--auto`）、`config.worktree` 一致性、`packed-refs`
//! 与定时 `touch_lower` 测试（C1 #5③、C7、S1/S3/S4/S10/M2/M3/M5/L3/L5）。没有 FUSE 时跳过依赖挂载的测试。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    MountCleanup, PauseGuard, Scratch, WAIT_LIMIT, aigit, cow_connect, fuse_or_skip, git,
    git_env as env, init_cow_repo, mounts_under, parse_json as json, readfs, repo_with_commits,
    run_prune, send_sig, set_mtime_ago, spawn_cow_mount_opts, wait_child_output, wait_for_ok,
    wait_head,
};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

/// S1：构建下层从开建 `.tmp-*` 到 `rename` 完成都持 `.locks/.tmp-*.lock` 排他锁，
/// 并发 `cow prune --expire 0` 绝不能删空发布中的下层。
#[test]
fn tmp_build_locked_until_after_rename_cannot_be_wiped_by_prune() {
    let lab = Scratch::new("prune-s1");
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&lab, &repo, &["init", "-q", "-b", "main"]);
    for i in 0..80 {
        lab.write(&format!("repo/d{}/f{i}.txt", i % 4), &format!("data-{i}\n"));
    }
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "many"]);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    aigit(&lab, &repo, &["init"]);

    let store = lab.path("store");
    let pause = PauseGuard::new(lab.path("pause-s1"));
    let mut build_cmd = readfs();
    build_cmd
        .args(["cow", "lower", "--repo"])
        .arg(&repo)
        .arg("--store")
        .arg(&store)
        .args(["--commit", &c0])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            pause.env_val("lower_build_before_rename"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = env(&lab, &mut build_cmd).spawn().unwrap();
    pause.wait_reached("lower_build_before_rename");

    let prune_json = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(prune_json["pruned_tmp"], serde_json::json!([]));

    pause.release();
    let build_out = wait_child_output("s1 cow lower build", child, WAIT_LIMIT);
    assert!(build_out.status.success(), "{build_out:?}");
    assert_eq!(json(&build_out)["written"], 80);
    for i in 0..80 {
        assert_eq!(
            std::fs::read_to_string(store.join(&c0).join(format!("d{}/f{i}.txt", i % 4))).unwrap(),
            format!("data-{i}\n")
        );
    }
}

/// S3-1：`prune_one` 拿到排他锁后复检引用，防止离线工作树在窗口内切入该下层被误删。
#[test]
fn prune_rechecks_refs_under_exclusive_lock_preventing_toctou() {
    if !fuse_or_skip("prune_rechecks_refs_under_exclusive_lock_preventing_toctou") {
        return;
    }
    let lab = Scratch::new("prune-s3-toctou");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let _b2 = lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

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

    let pause = PauseGuard::new(lab.path("pause-s3"));
    let mut prune_cmd = readfs();
    prune_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            pause.env_val("prune_after_collect_refs"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = env(&lab, &mut prune_cmd).spawn().unwrap();
    pause.wait_reached("prune_after_collect_refs");

    aigit_readfs::swap(
        &wt_layer,
        &b1.lower,
        Some(&b0.lower),
        &[PathBuf::from("foo.txt"), PathBuf::from("f1.txt")],
    )
    .unwrap();

    pause.release();
    let out = wait_child_output("s3 cow prune", child, WAIT_LIMIT);
    assert!(out.status.success(), "{out:?}");
    assert!(b1.lower.is_dir(), "锁内复检后必须保留 commits[1]");
}

/// S3-2/4 & C1 #5③：挂载立刻刷新 `last_used`；挂载期间即便控制套接字持续收到事件，
/// `touch_lower` 仍按距上次刷新定时触发；无权限建锁直接报错。
#[test]
fn mount_timer_touches_last_used_under_traffic_and_refuses_unwritable_locks() {
    if !fuse_or_skip("mount_timer_touches_last_used_under_traffic_and_refuses_unwritable_locks") {
        return;
    }
    let lab = Scratch::new("prune-s3-timer");
    let (repo, commits) = repo_with_commits(&lab, 2);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let _b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let lock0 = store.join(".locks").join(format!("{}.lock", commits[0]));
    set_mtime_ago(&b0.lower, 48 * 3600);
    set_mtime_ago(&lock0, 48 * 3600);

    let layer = lab.path("standalone");
    let mp = lab.path("mp");
    let (mut guard, _) = spawn_cow_mount_opts(
        Some(&b0.lower),
        &layer,
        Some(&mp),
        &[("AIGIT_READFS_TOUCH_INTERVAL_MS", "80")],
    );
    let age_now = SystemTime::now()
        .duration_since(std::fs::metadata(&lock0).unwrap().modified().unwrap())
        .unwrap_or_default();
    assert!(age_now < Duration::from_secs(60));

    // C1 #5③：把锁 mtime 拨回 48h 前，并在 80ms 周期内频繁向控制套接字发会失败的请求，
    // `touch_lower` 仍必须按墙钟定时刷新，绝不被套接字事件饿死！
    set_mtime_ago(&lock0, 48 * 3600);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_t = std::sync::Arc::clone(&stop);
    let layer_t = layer.clone();
    let pinger = std::thread::spawn(move || {
        while !stop_t.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = aigit_readfs::swap(&layer_t, &layer_t.join("nonexistent"), None, &[]);
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    wait_for_ok("wall-clock touch_lower fires under socket traffic", || {
        let age = std::fs::metadata(&lock0)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        if age.is_some_and(|a| a < Duration::from_secs(60)) {
            Ok(())
        } else {
            Err(format!("lock0 age={age:?}"))
        }
    });
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    pinger.join().unwrap();

    let mut child = guard.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = aigit_readfs::clean_mountpoint(&guard.mp);
    run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "1h"],
    );
    assert!(b0.lower.is_dir(), "SIGKILL 后应受刚刷新的宽限期保护");

    // S3-4：只读 store 建不出 `.locks` 时拒绝挂载。
    let ro_store = lab.path("ro-store");
    let ro_b = lower::build(&repo, &ro_store, &commits[0], None).unwrap();
    std::fs::remove_dir_all(ro_store.join(".locks")).unwrap();
    std::fs::set_permissions(&ro_store, std::fs::Permissions::from_mode(0o555)).unwrap();
    let res = Mount::cow_at(&ro_b.lower, lab.path("ro-layer"), lab.path("ro-mp"));
    std::fs::set_permissions(&ro_store, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(res.is_err());
}

/// S4 & M2：不完整根集拒绝、`--no-repo`、无锁下层不续命且 `--dry-run` 与实跑一致。
#[test]
fn prune_refuses_incomplete_roots_and_lockless_lower_matches_dry_run() {
    let lab = Scratch::new("prune-s4-m2");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let mut prev: Option<&str> = None;
    for c in &commits {
        lower::build(&repo, &store, c, prev).unwrap();
        prev = Some(c.as_str());
    }

    // S4：仓外缺 `--repo` 报 `not_a_repo`；缺 `--layer` 报错；`worktrees` 不可读中止。
    let outside = lab.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let mut out_cmd = readfs();
    out_cmd
        .current_dir(&outside)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    assert_eq!(
        json(&env(&lab, &mut out_cmd).output().unwrap())["error"],
        "not_a_repo"
    );
    let mut bad_l = readfs();
    bad_l
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0", "--layer"])
        .arg(lab.path("missing"));
    assert!(!env(&lab, &mut bad_l).output().unwrap().status.success());

    let wt_dir = repo.join(".git/worktrees");
    std::fs::create_dir_all(&wt_dir).unwrap();
    std::fs::set_permissions(&wt_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut unrd = readfs();
    unrd.current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let unrd_out = env(&lab, &mut unrd).output().unwrap();
    std::fs::set_permissions(&wt_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!unrd_out.status.success());

    // M2：无锁旧下层 `--dry-run` 与实跑一致且不因新建锁续命。
    let lock0 = store.join(".locks").join(format!("{}.lock", commits[0]));
    let lock1 = store.join(".locks").join(format!("{}.lock", commits[1]));
    let _ = std::fs::remove_file(&lock0);
    let _ = std::fs::remove_file(&lock1);
    set_mtime_ago(&store.join(&commits[0]), 48 * 3600);
    set_mtime_ago(&store.join(&commits[1]), 2 * 3600);
    let dry = run_prune(
        &lab,
        &repo,
        &[
            "--store",
            store.to_str().unwrap(),
            "--expire",
            "24h",
            "--dry-run",
        ],
    );
    assert_eq!(dry["pruned"], serde_json::json!([commits[0]]));
    assert!(!lock0.exists() && !lock1.exists());
    let real = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "24h"],
    );
    assert_eq!(real["pruned"], serde_json::json!([commits[0]]));
    assert!(!lock1.exists(), "M2：保留的无锁旧下层不能留下新锁续命");
    let real2 = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "1h"],
    );
    assert_eq!(real2["pruned"], serde_json::json!([commits[1]]));

    // S4 `--no-repo` 清空独立库。
    let nr = run_prune(
        &lab,
        &outside,
        &[
            "--no-repo",
            "--store",
            store.to_str().unwrap(),
            "--expire",
            "0",
        ],
    );
    assert_eq!(nr["pruned"].as_array().unwrap().len(), 1);
}

/// M3：并发 prune 在 `.prune.lock` 串行化且无残留 `.trash-*`。
#[test]
fn concurrent_prunes_serialize_without_trash_race() {
    let lab = Scratch::new("prune-m3");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let mut prev: Option<&str> = None;
    for c in &commits {
        lower::build(&repo, &store, c, prev).unwrap();
        prev = Some(c.as_str());
    }

    let pause = PauseGuard::new(lab.path("pause-m3"));
    let mut p1_cmd = readfs();
    p1_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"])
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            pause.env_val("prune_before_trash_remove"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let p1 = env(&lab, &mut p1_cmd).spawn().unwrap();
    pause.wait_reached("prune_before_trash_remove");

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
    pause.release();
    assert!(
        wait_child_output("prune p1", p1, WAIT_LIMIT)
            .status
            .success()
    );
    assert!(
        wait_child_output("prune p2", p2, WAIT_LIMIT)
            .status
            .success()
    );
    for entry in std::fs::read_dir(&store).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".trash-"), "不应残留 {name}");
    }
}

/// M5：`aigit-readfs.pruneExpire` 默认 7d、非法值报 `"config"`、`never` 保留提交只清孤儿。
#[test]
fn prune_expire_config_invalid_and_never_keeps_commits() {
    assert_eq!(lower::DEFAULT_EXPIRE_SECS, 7 * 24 * 3600);
    let lab = Scratch::new("prune-m5");
    let (repo, commits) = repo_with_commits(&lab, 2);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let _b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    set_mtime_ago(&b0.lower, 48 * 3600);

    git(
        &lab,
        &repo,
        &["config", "aigit-readfs.pruneExpire", "bogus"],
    );
    let mut bad = readfs();
    bad.current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store);
    assert_eq!(
        json(&env(&lab, &mut bad).output().unwrap())["error"],
        "config"
    );

    git(
        &lab,
        &repo,
        &["config", "aigit-readfs.pruneExpire", "never"],
    );
    std::fs::create_dir_all(store.join(".tmp-orphan-never")).unwrap();
    let nv = run_prune(&lab, &repo, &["--store", store.to_str().unwrap()]);
    assert_eq!(nv["expire_secs"], Value::Null);
    assert_eq!(nv["pruned"], serde_json::json!([]));
    assert_eq!(nv["pruned_tmp"], serde_json::json!([".tmp-orphan-never"]));
    assert!(b0.lower.is_dir());
}

/// S10 / C7 #1 & #2 & #4：
/// - 链接工作树 `config.worktree` 里的 `aigit-readfs.autoPrune`/`pruneExpire` 被 `cow follow` 完整尊重；
/// - `packed-refs` 下清理正确保留主干与工作树下层；
/// - 仅存在孤儿 `.tmp-*`（无过期提交）时 `cow follow` 照样触发后台清理而非写退避跳过。
#[test]
fn auto_prune_respects_worktree_config_cleans_orphans_and_handles_packed_refs() {
    if !fuse_or_skip("auto_prune_respects_worktree_config_cleans_orphans_and_handles_packed_refs") {
        return;
    }
    let lab = Scratch::new("prune-auto-c7");
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    // C7 #1：仓库级禁用自动清理（autoPrune=0），链接工作树 `config.worktree` 开启 autoPrune=1, pruneExpire=0。
    let initial = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "0"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "7d"]);
    git(
        &lab,
        &w2.path,
        &["config", "--worktree", "aigit-readfs.autoPrune", "1"],
    );
    git(
        &lab,
        &w2.path,
        &["config", "--worktree", "aigit-readfs.pruneExpire", "0"],
    );

    lab.write("w1/other.txt", "c7-1\n");
    aigit(&lab, &w1, &["land"]);
    let m1 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_head(&lab, &w2.path, &m1, "w2 follows m1");
    wait_for_ok("worktree auto-prune removes initial", || {
        if !w2.store.join(&initial).exists() {
            Ok(())
        } else {
            Err(format!("store 仍含 {initial}"))
        }
    });

    // C7 #4 + S10：打包进 `packed-refs`（无松散 `refs/aigit/main`）后清理必须保留主干下层。
    common::settle_repo(&lab, &repo);
    git(&lab, &repo, &["pack-refs", "--all", "--prune"]);
    assert!(!repo.join(".git/refs/aigit/main").exists());
    run_prune(
        &lab,
        &repo,
        &["--store", w2.store.to_str().unwrap(), "--expire", "0"],
    );
    assert!(
        w2.store.join(&m1).is_dir(),
        "packed-refs 主干下层绝不能被误删"
    );

    // C7 #2：无过期提交（宽限期 7d）、但有 1 个孤儿 `.tmp-only` 时，自动清理必须清理该孤儿而不是写退避跳过！
    git(
        &lab,
        &w2.path,
        &["config", "--worktree", "aigit-readfs.autoPrune", "32"],
    );
    git(
        &lab,
        &w2.path,
        &["config", "--worktree", "aigit-readfs.pruneExpire", "7d"],
    );
    let _ = std::fs::remove_file(w2.store.join(".last-prune"));
    let orphan = w2.store.join(".tmp-orphan-only");
    std::fs::create_dir_all(&orphan).unwrap();
    lab.write("w1/other.txt", "trigger-orphan\n");
    aigit(&lab, &w1, &["land"]);
    let m2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_head(&lab, &w2.path, &m2, "w2 follows m2");
    wait_for_ok("orphan-only auto-prune cleans orphan", || {
        if !orphan.exists() {
            Ok(())
        } else {
            Err(format!("orphan={} 仍存在", orphan.display()))
        }
    });
}

/// L3 & L5：非提交目录不建孤儿锁；大文件流式 `cat-file --batch` 完整构建。
#[test]
fn non_commit_dir_skips_lock_and_streams_large_blob() {
    if !fuse_or_skip("non_commit_dir_skips_lock_and_streams_large_blob") {
        return;
    }
    let lab = Scratch::new("prune-l3-l5");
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

fn is_readfs_pid_alive(pid: u32) -> bool {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    String::from_utf8_lossy(&raw).contains("aigit-readfs")
}

/// 回归（插件零散第二轮第四节）：测试中途（或 panic 时）挂载点正被占用（礼貌卸载 EBUSY），
/// `MountCleanup` Drop 守卫仍必须把 FUSE 挂载和守护进程清干净，不留残留。
#[test]
fn mount_cleanup_unmounts_busy_fuse_and_exits_daemon_on_panic() {
    if !fuse_or_skip("mount_cleanup_unmounts_busy_fuse_and_exits_daemon_on_panic") {
        return;
    }
    let lab = Scratch::new("prune-auto-panic-drop");
    let repo = init_cow_repo(&lab);
    let w2_path = lab.path("w2");
    let root = lab.root.clone();
    let pid_slot = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let pid_writer = std::sync::Arc::clone(&pid_slot);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 先声明句柄再声明 cleanup，保证 unwind 时 cleanup 先于句柄 drop，复现 EBUSY。
        let mut _busy_handle: Option<std::fs::File> = None;
        let mut cleanup = MountCleanup::new(root.clone());
        let w2 = cow_connect(&lab, &repo, &w2_path, &mut cleanup);
        pid_writer.store(w2.pid, std::sync::atomic::Ordering::SeqCst);
        _busy_handle = Some(std::fs::File::open(&w2.path).unwrap());
        panic!("simulated test failure while mountpoint is busy");
    }));
    assert!(panicked.is_err());

    let pid = pid_slot.load(std::sync::atomic::Ordering::SeqCst);
    assert!(pid > 0);
    let left_mounts = mounts_under(&root);
    let daemon_alive = is_readfs_pid_alive(pid);
    if !left_mounts.is_empty() || daemon_alive {
        if daemon_alive {
            let _ = send_sig(pid, "-KILL");
        }
        for mp in &left_mounts {
            let _ = std::process::Command::new("fusermount3")
                .args(["-u", "-z", "--"])
                .arg(mp)
                .status();
        }
    }
    assert!(
        left_mounts.is_empty(),
        "Drop 守卫在 panic 且挂载点繁忙时也应卸干净，仍残留：{left_mounts:?}"
    );
    assert!(
        !daemon_alive,
        "Drop 守卫在 panic 后不应残留 FUSE 守护进程 pid={pid}"
    );
}
