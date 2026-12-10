//! 旧下层清理（`aigit-readfs cow prune`）与换下层顺带清理：
//! - 保留主干、已挂或未挂工作树正在用的下层、以及宽限期内的新下层；
//! - 绝不删除任何正在被挂载使用的下层（哪怕 `--expire 0`、工作树记录被删、独立挂载或并发清理）；
//! - 超过 `aigit-readfs.autoPrune` 阈值时 `cow follow` 顺带清理。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    MountCleanup, Scratch, aigit, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    readfs, repo_with_commits, run_prune, set_mtime_ago, spawn_cow_mount, wait_for_ok, wait_head,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 保留主干、未挂但有工作树引用的下层、以及 7 天宽限期内的下层；`--dry-run` 不删；
/// 过期且无引用的下层与孤儿 `.tmp-*` 被删。
#[test]
fn prune_respects_main_worktree_refs_grace_period_and_dry_run() {
    if !fuse_or_skip("prune_respects_main_worktree_refs_grace_period_and_dry_run") {
        return;
    }
    let lab = Scratch::new("prune-rules");
    let (repo, commits) = repo_with_commits(&lab, 4);
    let store = lab.path("store");
    let mut prev: Option<&str> = None;
    for c in &commits {
        lower::build(&repo, &store, c, prev).unwrap();
        prev = Some(c.as_str());
    }
    let mut init_cmd = readfs();
    init_cmd
        .args(["cow", "init", "--repo"])
        .arg(&repo)
        .arg("--layer")
        .arg(lab.path("wt-layer"))
        .arg("--store")
        .arg(&store)
        .args(["--commit", &commits[1], "--branch", "aigit/wt1"]);
    assert!(env(&lab, &mut init_cmd).output().unwrap().status.success());

    std::fs::create_dir_all(store.join(".tmp-orphan-999999")).unwrap();
    std::fs::write(store.join(".tmp-orphan-999999/x"), "x").unwrap();
    std::fs::create_dir_all(store.join("notes")).unwrap();

    // 默认宽限期（7 天）：刚建的 commits[0] 与 commits[2] 都在宽限期内，不删。
    let store_s = store.to_str().unwrap();
    let res = run_prune(&lab, &repo, &["--store", store_s]);
    assert_eq!(res["pruned"], serde_json::json!([]), "{res}");
    assert_eq!(res["kept"]["main"], 1);
    assert_eq!(res["kept"]["referenced"], 1);
    assert_eq!(res["kept"]["recent"], 2);
    assert_eq!(res["pruned_tmp"], serde_json::json!([".tmp-orphan-999999"]));

    // 拨回 commits[0] 的目录和锁文件时间到 48 小时前（不吞错）。
    set_mtime_ago(&store.join(&commits[0]), 48 * 3600);
    set_mtime_ago(
        &store.join(".locks").join(format!("{}.lock", commits[0])),
        48 * 3600,
    );

    let dry = run_prune(
        &lab,
        &repo,
        &["--store", store_s, "--expire", "1h", "--dry-run"],
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["pruned"], serde_json::json!([commits[0]]));
    assert!(store.join(&commits[0]).is_dir());

    let real = run_prune(&lab, &repo, &["--store", store_s, "--expire", "1h"]);
    assert_eq!(real["pruned"], serde_json::json!([commits[0]]));
    assert!(!store.join(&commits[0]).exists() && store.join("notes").is_dir());

    let now = run_prune(&lab, &repo, &["--store", store_s, "--expire", "now"]);
    assert_eq!(now["pruned"], serde_json::json!([commits[2]]));
    assert!(store.join(&commits[1]).is_dir() && store.join(&commits[3]).is_dir());
}

/// 正在被挂载使用的下层绝不可能被删——哪怕 `--expire 0`、无工作树登记、或并发清理；
/// 换下层或卸载之后才可删。
#[test]
fn mounted_lower_can_never_be_pruned_even_with_expire_zero_and_no_worktree() {
    if !fuse_or_skip("mounted_lower_can_never_be_pruned_even_with_expire_zero_and_no_worktree") {
        return;
    }
    let lab = Scratch::new("prune-mounted");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let _b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let _b2 = lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();
    let store_s = store.to_str().unwrap();

    let layer = lab.path("unregistered-layer");
    let mount = Mount::cow_at(&b0.lower, &layer, lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();

    let res = run_prune(&lab, &repo, &["--store", store_s, "--expire", "0"]);
    assert_eq!(res["pruned"], serde_json::json!([commits[1]]), "{res}");
    assert_eq!(res["kept"]["mounted"], 1);
    assert!(b0.lower.is_dir());

    let sw = aigit_readfs::swap(
        &layer,
        &store.join(&commits[2]),
        Some(&b0.lower),
        &[
            PathBuf::from("foo.txt"),
            PathBuf::from("f1.txt"),
            PathBuf::from("f2.txt"),
        ],
    )
    .unwrap();
    assert_eq!(sw["mounted"], true);
    assert_eq!(std::fs::read_to_string(mp.join("foo.txt")).unwrap(), "v2\n");

    run_prune(&lab, &repo, &["--store", store_s, "--expire", "1h"]);
    assert!(b0.lower.is_dir(), "刚换下来的下层应受宽限期保护");
    let res_now = run_prune(&lab, &repo, &["--store", store_s, "--expire", "0"]);
    assert_eq!(res_now["pruned"], serde_json::json!([commits[0]]));

    // 并发线程疯狂 prune --expire 0 时双活挂载持续读绝不出错。
    let b0_rebuilt = lower::build(&repo, &store, &commits[0], Some(&commits[2])).unwrap();
    let m_race = Mount::cow_at(
        &b0_rebuilt.lower,
        lab.path("race-layer"),
        lab.path("race-mp"),
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pruner = {
        let (stop, store, repo) = (Arc::clone(&stop), store.clone(), repo.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = lower::prune(&lower::PruneOptions {
                    store: store.clone(),
                    repo: Some(repo.clone()),
                    expire: Duration::ZERO,
                    extra_layers: vec![],
                    dry_run: false,
                });
            }
        })
    };
    for _ in 0..40 {
        assert_eq!(
            std::fs::read_to_string(m_race.mountpoint().join("foo.txt")).unwrap(),
            "v0\n"
        );
        assert_eq!(std::fs::read_to_string(mp.join("foo.txt")).unwrap(), "v2\n");
    }
    stop.store(true, Ordering::Relaxed);
    pruner.join().unwrap();
    m_race.unmount().unwrap();
    mount.unmount().unwrap();
}

/// 超过 `aigit-readfs.autoPrune` 阈值时，`cow follow` 换完下层脱离后台顺带清理过期旧下层。
#[test]
fn cow_follow_auto_prunes_when_store_exceeds_threshold() {
    if !fuse_or_skip("cow_follow_auto_prunes_when_store_exceeds_threshold") {
        return;
    }
    let lab = Scratch::new("prune-auto");
    let (repo, _) = repo_with_commits(&lab, 1);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    git(&lab, &repo, &["config", "aigit-readfs.autoPrune", "2"]);
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "0"]);

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let mut mains = vec![git(&lab, &w2.path, &["rev-parse", "HEAD"])];
    for i in 1..=3 {
        lab.write("w1/foo.txt", &format!("land-{i}\n"));
        aigit(&lab, &w1, &["land"]);
        let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
        wait_head(&lab, &w2.path, &main, "w2 follows");
        mains.push(main);
    }

    assert!(w2.store.join(mains.last().unwrap()).is_dir());
    wait_for_ok("background auto prune removes oldest", || {
        if !w2.store.join(&mains[0]).exists() {
            Ok(())
        } else {
            Err(format!("store 仍含 {}", mains[0]))
        }
    });
    assert_eq!(
        std::fs::read_to_string(w2.path.join("foo.txt")).unwrap(),
        "land-3\n"
    );
    common::settle_repo(&lab, &repo);
    cow_unmount(&lab, &w2.layer);
}

/// 挂载进程被 SIGKILL 后内核自动释放下层共享锁，随后 `cow prune --expire 0` 可回收；
/// 给 `--layer` 时仍按引用保留独立层记着的下层。
#[test]
fn sigkill_releases_lower_lock_and_extra_layer_flag_protects_unmounted_layer() {
    if !fuse_or_skip("sigkill_releases_lower_lock_and_extra_layer_flag_protects_unmounted_layer") {
        return;
    }
    let lab = Scratch::new("prune-sigkill");
    let (repo, commits) = repo_with_commits(&lab, 2);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let _b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let (layer, mp) = (lab.path("standalone-layer"), lab.path("mp"));
    let store_s = store.to_str().unwrap();

    let (mut guard, _) = spawn_cow_mount(&b0.lower, &layer, &mp);
    let alive = run_prune(&lab, &repo, &["--store", store_s, "--expire", "0"]);
    assert_eq!(alive["kept"]["mounted"], 1);
    assert!(b0.lower.is_dir());

    let mut child = guard.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = aigit_readfs::clean_mountpoint(&guard.mp);

    let kept = run_prune(
        &lab,
        &repo,
        &[
            "--store",
            store_s,
            "--expire",
            "0",
            "--layer",
            layer.to_str().unwrap(),
        ],
    );
    assert_eq!(kept["kept"]["referenced"], 1);
    assert!(b0.lower.is_dir());

    let gone = run_prune(&lab, &repo, &["--store", store_s, "--expire", "0"]);
    assert_eq!(gone["pruned"], serde_json::json!([commits[0]]));
    assert!(!b0.lower.exists());
}
