//! 旧下层清理（`aigit-readfs cow prune`）与换下层顺带清理：
//! - 保留主干、已挂或未挂工作树正在用的下层、以及宽限期内的新下层；
//! - 绝不删除任何正在被挂载使用的下层（哪怕 `--expire 0`、工作树记录被删、独立挂载、或并发清理）；
//! - 清理被强杀留下的孤儿 `.tmp-*` 目录，但不动正在构建中的临时目录；
//! - 超过 `aigit.cowAutoPrune` 阈值时 `cow follow` 顺带清理。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{Scratch, fuse_or_skip, readfs};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

fn env<'a>(lab: &Scratch, cmd: &'a mut Command) -> &'a mut Command {
    let config = lab.path("gitconfig");
    if !config.exists() {
        lab.write(
            "gitconfig",
            "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n",
        );
    }
    let aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    cmd.env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", aigit)
        .env_remove("GIT_DIR")
        .env_remove("AIGIT_DIR")
}

fn git(lab: &Scratch, dir: &Path, args: &[&str]) -> String {
    let out = env(lab, Command::new("git").current_dir(dir).args(args))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "not json (code={:?}): stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn aigit(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    let bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let mut cmd = Command::new(bin);
    let out = env(lab, cmd.current_dir(dir).arg("--json").args(args))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit {args:?}: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
}

fn repo_with_commits(lab: &Scratch, count: usize) -> (PathBuf, Vec<String>) {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    let mut commits = Vec::new();
    for i in 0..count {
        lab.write("repo/f.txt", &format!("v{i}\n"));
        lab.write(&format!("repo/file_{i}.txt"), &format!("content {i}\n"));
        git(lab, &repo, &["add", "-A"]);
        git(lab, &repo, &["commit", "-q", "-m", &format!("c{i}")]);
        commits.push(git(lab, &repo, &["rev-parse", "HEAD"]));
    }
    aigit(lab, &repo, &["init"]);
    (repo, commits)
}

fn run_prune(lab: &Scratch, cwd: &Path, args: &[&str]) -> Value {
    let mut cmd = readfs();
    cmd.current_dir(cwd).args(["cow", "prune"]).args(args);
    let out = env(lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow prune {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
}

/// 参照 git gc/worktree prune：保留主干、未挂但有工作树引用的下层、以及宽限期内的下层；
/// `--dry-run` 不删；过期且无引用的下层与孤儿 `.tmp-*` 被删。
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
    // 建一个未挂着的工作树指向 commits[1]：即使没挂着，它的下层也必须保留。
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

    // 放一个孤儿 `.tmp-orphan` 和一个非提交目录 `notes`（prune 绝不能误删非提交目录）。
    std::fs::create_dir_all(store.join(".tmp-orphan-999999")).unwrap();
    std::fs::write(store.join(".tmp-orphan-999999/x"), "x").unwrap();
    std::fs::create_dir_all(store.join("notes")).unwrap();

    // 默认宽限期（24 小时）：刚建的 commits[0] 和 commits[2] 都在宽限期内，不删。
    let res = run_prune(&lab, &repo, &["--store", store.to_str().unwrap()]);
    assert_eq!(res["pruned"], serde_json::json!([]), "{res}");
    assert_eq!(res["kept"]["main"], 1, "{res}");
    assert_eq!(res["kept"]["referenced"], 1, "{res}");
    assert_eq!(res["kept"]["recent"], 2, "{res}");
    assert_eq!(
        res["pruned_tmp"],
        serde_json::json!([".tmp-orphan-999999"]),
        "{res}"
    );
    assert!(store.join(&commits[0]).is_dir());
    assert!(store.join(&commits[2]).is_dir());
    assert!(store.join("notes").is_dir());

    // 把 commits[0] 的目录和锁文件时间拨到 2 天前：超过 1h 宽限期，commits[2] 仍是新的。
    let old = SystemTime::now() - Duration::from_secs(48 * 3600);
    let times = std::fs::FileTimes::new().set_modified(old);
    std::fs::File::open(store.join(&commits[0]))
        .unwrap()
        .set_times(times)
        .unwrap();
    if let Ok(f) = std::fs::OpenOptions::new()
        .write(true)
        .open(store.join(".locks").join(format!("{}.lock", commits[0])))
    {
        let _ = f.set_times(times);
    }

    // `--dry-run` 只报告将删 commits[0]，不动磁盘。
    let dry = run_prune(
        &lab,
        &repo,
        &[
            "--store",
            store.to_str().unwrap(),
            "--expire",
            "1h",
            "--dry-run",
        ],
    );
    assert_eq!(dry["dry_run"], true, "{dry}");
    assert_eq!(dry["pruned"], serde_json::json!([commits[0]]), "{dry}");
    assert!(store.join(&commits[0]).is_dir());

    // 真正清理 `--expire 1h`：只删 commits[0]，commits[1]（工作树引用）、commits[2]（宽限期）、
    // commits[3]（主干）和 `notes` 都在。
    let real = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "1h"],
    );
    assert_eq!(real["pruned"], serde_json::json!([commits[0]]), "{real}");
    assert!(!store.join(&commits[0]).exists());
    assert!(store.join(&commits[1]).is_dir());
    assert!(store.join(&commits[2]).is_dir());
    assert!(store.join(&commits[3]).is_dir());
    assert!(store.join("notes").is_dir());

    // `--expire now`：commits[2] 也被删，主干和工作树引用的仍在。
    let now = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "now"],
    );
    assert_eq!(now["pruned"], serde_json::json!([commits[2]]), "{now}");
    assert!(!store.join(&commits[2]).exists());
    assert!(store.join(&commits[1]).is_dir());
    assert!(store.join(&commits[3]).is_dir());
}

/// 硬约束：正在被挂载使用的下层绝不可能被删——哪怕 `--expire 0`、没有在任何 git 工作树登记、
/// 甚至独立挂载；换下层或卸载之后才可删。
#[test]
fn mounted_lower_can_never_be_pruned_even_with_expire_zero_and_no_worktree() {
    if !fuse_or_skip("mounted_lower_can_never_be_pruned_even_with_expire_zero_and_no_worktree") {
        return;
    }
    let lab = Scratch::new("prune-mounted");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let b1 = lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    let _b2 = lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

    // 独立挂一个没有任何 git worktree 登记的层，指向最旧的 commits[0]。
    let layer = lab.path("unregistered-layer");
    let mount = Mount::cow_at(&b0.lower, &layer, lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();

    // `cow prune --expire 0`（不传 `--layer`）：commits[1] 可删，commits[0] 因活挂载锁着绝不删！
    let res = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(res["pruned"], serde_json::json!([commits[1]]), "{res}");
    assert_eq!(res["kept"]["mounted"], 1, "{res}");
    assert!(b0.lower.is_dir(), "正在挂着的下层绝不能被删");
    assert_eq!(std::fs::read_to_string(mp.join("f.txt")).unwrap(), "v0\n");

    // 换下层到 commits[2] 之后：commits[0] 不再被挂着，再 `--expire 0` 就能清掉。
    let sw = aigit_readfs::swap(
        &layer,
        &store.join(&commits[2]),
        Some(&b0.lower),
        &[
            PathBuf::from("f.txt"),
            PathBuf::from("file_1.txt"),
            PathBuf::from("file_2.txt"),
        ],
    )
    .unwrap();
    assert_eq!(sw["mounted"], true, "{sw}");
    assert_eq!(std::fs::read_to_string(mp.join("f.txt")).unwrap(), "v2\n");

    // 刚换下层时，旧下层的锁时间刚被更新：默认宽限期保护它，但 `--expire 0` 可以立即清掉。
    let res_grace = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "1h"],
    );
    assert!(
        b0.lower.is_dir(),
        "刚换下来的下层应受宽限期保护：{res_grace}"
    );

    let res_now = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(
        res_now["pruned"],
        serde_json::json!([commits[0]]),
        "{res_now}"
    );
    assert!(!b0.lower.exists());

    // 同时验证：重建 commits[0] 并挂上之后，用并发线程疯狂跑 `cow prune --expire 0`，
    // 主线程持续读两个活挂载，活挂载绝不丢下层。
    let b0_rebuilt = lower::build(&repo, &store, &commits[0], Some(&commits[2])).unwrap();
    let m_race = Mount::cow_at(
        &b0_rebuilt.lower,
        lab.path("race-layer"),
        lab.path("race-mp"),
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let store_bg = store.clone();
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
        }
    });
    for _ in 0..40 {
        assert_eq!(
            std::fs::read_to_string(m_race.mountpoint().join("f.txt")).unwrap(),
            "v0\n"
        );
        assert_eq!(std::fs::read_to_string(mp.join("f.txt")).unwrap(), "v2\n");
    }
    stop.store(true, Ordering::Relaxed);
    pruner.join().unwrap();
    m_race.unmount().unwrap();
    mount.unmount().unwrap();
    let _ = b1;
}

/// 超过 `aigit.cowAutoPrune` 阈值时，`cow follow` 换完下层会顺带清理过期的旧下层。
#[test]
fn cow_follow_auto_prunes_when_store_exceeds_threshold() {
    if !fuse_or_skip("cow_follow_auto_prunes_when_store_exceeds_threshold") {
        return;
    }
    let lab = Scratch::new("prune-auto");
    let (repo, _) = repo_with_commits(&lab, 1);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    // 配低阈值和 0 宽限期，方便在单次测试里触发顺带清理。
    git(&lab, &repo, &["config", "aigit.cowAutoPrune", "2"]);
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "0"]);

    let w2 = lab.path("w2");
    let mut cmd = readfs();
    cmd.current_dir(&repo).args(["cow", "connect"]).arg(&w2);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = json(&out);
    let store = PathBuf::from(said["store"].as_str().unwrap());
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    let w2_canon = w2.canonicalize().unwrap();

    // 连续落地 3 次，让 w2 依次跟上主干；第 3 次时库里超过 2 份下层，触发顺带清理。
    let mut mains = vec![said["base"].as_str().unwrap().to_string()];
    for i in 1..=3 {
        lab.write("w1/f.txt", &format!("land-{i}\n"));
        aigit(&lab, &w1, &["land"]);
        let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
        aigit_plugin_kit::testing::wait_until("w2 follows", Duration::from_secs(30), || {
            git(&lab, &w2_canon, &["rev-parse", "HEAD"]) == main
        });
        mains.push(main);
    }

    // 最早的旧下层已被自动清理，最新主干的下层完好无损。
    let latest = mains.last().unwrap();
    assert!(store.join(latest).is_dir());
    assert!(
        !store.join(&mains[0]).exists(),
        "超过 aigit.cowAutoPrune 后最早的旧下层应被 cow follow 顺带清掉；当前目录：{:?}",
        std::fs::read_dir(&store)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        std::fs::read_to_string(w2_canon.join("f.txt")).unwrap(),
        "land-3\n"
    );

    let mut um = readfs();
    um.args(["cow", "unmount", "--layer"]).arg(&layer);
    assert!(env(&lab, &mut um).output().unwrap().status.success());
}

/// 挂载进程被 SIGKILL 后内核自动释放下层共享锁，随后 `cow prune --expire 0` 可回收该下层；
/// 给 `--layer` 时则按引用保留独立层记着的下层。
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
    let layer = lab.path("standalone-layer");
    let mp = lab.path("mp");

    let mut child = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(&b0.lower)
        .arg("--layer")
        .arg(&layer)
        .arg("--mountpoint")
        .arg(&mp)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");

    // 活进程持共享锁：prune --expire 0 不删 commits[0]。
    let alive = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(alive["kept"]["mounted"], 1, "{alive}");
    assert!(b0.lower.is_dir());

    // 强杀进程并清掉断连挂载点：共享锁自动释放。
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = aigit_readfs::clean_mountpoint(&mp);

    // 传 `--layer` 时仍按引用保留 commits[0]。
    let kept = run_prune(
        &lab,
        &repo,
        &[
            "--store",
            store.to_str().unwrap(),
            "--expire",
            "0",
            "--layer",
            layer.to_str().unwrap(),
        ],
    );
    assert_eq!(kept["kept"]["referenced"], 1, "{kept}");
    assert!(b0.lower.is_dir());

    // 不传 `--layer`：内核已释放共享锁，commits[0] 立即被回收。
    let gone = run_prune(
        &lab,
        &repo,
        &["--store", store.to_str().unwrap(), "--expire", "0"],
    );
    assert_eq!(gone["pruned"], serde_json::json!([commits[0]]), "{gone}");
    assert!(!b0.lower.exists());
}
