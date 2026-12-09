//! 端到端 `cow follow` 协作安全回归测试（S5、S10、S11、S12、M5、M21-3）。
//!
//! 全部为默认级集成测试；每个测试结束干净卸载，不留任何 FUSE 挂载或后台进程。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::lower;
use common::{
    MountCleanup, Scratch, aigit, cow_connect, fuse_or_skip, git, git_env as env, init_cow_repo,
    parse_json as json, readfs,
};
use std::process::Stdio;
use std::time::Duration;

/// S5：`aigit sync` 更新已跟踪文件（git 底层 `unlink+create` 留下白名单）后，
/// 后续无关主干推进时 `cow follow` 必须正常跟上并清理冗余副本与白名单，绝不永久卡死。
#[test]
fn s5_aigit_sync_updating_tracked_file_does_not_jam_subsequent_follow() {
    if !fuse_or_skip("s5_aigit_sync_updating_tracked_file_does_not_jam_subsequent_follow") {
        return;
    }
    let lab = Scratch::new("s5-sync-follow");
    let mut cleanup = MountCleanup {
        layers: Vec::new(),
        root: lab.root.clone(),
    };
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    // w2 持 hold 期间 w1 改已跟踪文件 run.sh 并落地；w2 跑纯 `aigit sync` 吸进更新。
    aigit(
        &lab,
        &w2.path,
        &["hold", "--key", "sync-test", "--for", "60"],
    );
    lab.write("w1/run.sh", "#!/bin/sh\necho v1\n");
    aigit(&lab, &w1, &["land"]);
    aigit(&lab, &w2.path, &["sync"]);
    assert_eq!(
        std::fs::read_to_string(w2.path.join("run.sh")).unwrap(),
        "#!/bin/sh\necho v1\n"
    );

    // 放开 hold，w1 改无关文件 other.txt 并落地：w2 必须顺利跟上且上层恢复干净。
    aigit(&lab, &w2.path, &["hold", "--key", "sync-test", "--release"]);
    lab.write("w1/other.txt", "o1\n");
    aigit(&lab, &w1, &["land"]);
    let main2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until("w2 follows after sync", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main2
    });
    assert_eq!(
        std::fs::read_to_string(w2.path.join("other.txt")).unwrap(),
        "o1\n"
    );
    assert_eq!(
        std::fs::read_to_string(w2.path.join("run.sh")).unwrap(),
        "#!/bin/sh\necho v1\n"
    );
    let ch = aigit_readfs::changes(&w2.layer).unwrap();
    assert_eq!(ch.changed, vec![".git"], "{ch:?}");
    assert!(ch.deleted.is_empty(), "{ch:?}");
}

/// S10 & M5：`cow follow` 遇到大量已过期旧下层触发自动清理时，脱离到后台跑 `cow prune --auto`，
/// 返回 `"prune_started": true` 且不在 `swap` 和内核 `settle` 之间同步阻塞删除目录。
#[test]
fn s10_cow_follow_detaches_auto_prune_without_blocking_settle() {
    if !fuse_or_skip("s10_cow_follow_detaches_auto_prune_without_blocking_settle") {
        return;
    }
    let lab = Scratch::new("s10-detach");
    let mut cleanup = MountCleanup {
        layers: Vec::new(),
        root: lab.root.clone(),
    };
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    git(&lab, &repo, &["config", "aigit.cowAutoPrune", "2"]);
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "0"]);

    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    // 预先造出 4 份旧提交下层以触发自动清理。
    let mut old_commits = Vec::new();
    for i in 1..=4 {
        lab.write("w1/other.txt", &format!("prep-{i}\n"));
        aigit(&lab, &w1, &["land"]);
        let m = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
        lower::build(&repo, &w2.store, &m, None).unwrap();
        old_commits.push(m);
    }
    let latest = old_commits.last().unwrap().clone();
    aigit_plugin_kit::testing::wait_until("w2 catches up prep", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == latest
    });
    for extra in &old_commits[..3] {
        lower::build(&repo, &w2.store, extra, None).unwrap();
    }
    let _ = std::fs::remove_file(w2.store.join(".last-prune"));
    lab.write("w1/other.txt", "trigger-detach\n");
    git(&lab, &w1, &["add", "-A"]);
    git(&lab, &w1, &["commit", "-q", "-m", "trigger"]);
    let next_commit = git(&lab, &w1, &["rev-parse", "HEAD"]);

    let payload = serde_json::json!({
        "dir": w2.path.display().to_string(),
        "git_dir": git(&lab, &w2.path, &["rev-parse", "--git-dir"]),
        "head": latest,
        "old_main": latest,
        "new_main": next_commit,
        "tree": next_commit,
        "paths": ["other.txt"],
    });
    let mut follow = readfs();
    follow
        .args(["cow", "follow", "--layer"])
        .arg(&w2.layer)
        .arg("--store")
        .arg(&w2.store)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = env(&lab, &mut follow).spawn().unwrap();
    aigit_plugin_kit::testing::write_stdin(
        child.stdin.take().unwrap(),
        format!("{payload}\n").as_bytes(),
    );
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let v = json(&out);
    assert_eq!(
        v["prune_started"], true,
        "应脱离后台清理而不是同步阻塞：{v}"
    );
    aigit_plugin_kit::testing::wait_until(
        "detached prune finishes",
        Duration::from_secs(10),
        || !w2.store.join(&old_commits[0]).exists(),
    );
}

/// S11 & M21-3：
/// - 主干含 `git add -f` 的被忽略文件时，`cow follow` 换前拦截拒绝，绝不导致 HEAD 与 lower 脱节；
///   随后运行 `aigit sync` 可正常并入。
/// - 本地工作树存在挡路的被忽略文件（`info/exclude`）时，`cow follow` 同样拒绝并完整保留本地文件。
#[test]
fn s11_and_m21_ignored_files_do_not_desync_or_clobber() {
    if !fuse_or_skip("s11_and_m21_ignored_files_do_not_desync_or_clobber") {
        return;
    }
    let lab = Scratch::new("s11-ignored");
    let mut cleanup = MountCleanup {
        layers: Vec::new(),
        root: lab.root.clone(),
    };
    let repo = init_cow_repo(&lab);
    lab.write("repo/.gitignore", "*.gen\n");
    git(&lab, &repo, &["add", ".gitignore"]);
    git(&lab, &repo, &["commit", "-q", "-m", "ignore"]);
    aigit(&lab, &repo, &["sync"]);

    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let base_before = git(&lab, &w2.path, &["rev-parse", "HEAD"]);
    let lower_before = aigit_readfs::read_lower(&w2.layer).unwrap().unwrap();

    // S11：w1 强行 `git add -f a.gen` 并落地到主干。
    lab.write("w1/a.gen", "generated\n");
    git(&lab, &w1, &["add", "-f", "a.gen"]);
    aigit(&lab, &w1, &["land"]);
    let main_after = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_ne!(main_after, base_before);

    let mut err_msg = String::new();
    aigit_plugin_kit::testing::wait_until("spread finishes", Duration::from_secs(15), || {
        let st = aigit(&lab, &w2.path, &["status"]);
        if let Some(msg) = st["catch_up_error"].as_str() {
            err_msg = msg.to_string();
            return true;
        }
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main_after
    });
    let head_now = git(&lab, &w2.path, &["rev-parse", "HEAD"]);
    let lower_now = aigit_readfs::read_lower(&w2.layer).unwrap().unwrap();
    if head_now != main_after {
        assert!(
            err_msg.contains("a.gen") || err_msg.contains("git add -f"),
            "预期在 catch_up_error 报出被忽略路径 a.gen：{err_msg:?}"
        );
        assert_eq!(
            lower_now, lower_before,
            "HEAD 停在旧提交时 <layer>/lower 绝不能提前切到新主干（S11 脱节）"
        );
    }

    // 手动 `aigit sync` 照常并入 `a.gen`。
    aigit(&lab, &w2.path, &["sync"]);
    assert_eq!(git(&lab, &w2.path, &["rev-parse", "HEAD"]), main_after);
    assert_eq!(
        std::fs::read_to_string(w2.path.join("a.gen")).unwrap(),
        "generated\n"
    );

    // M21-3：w2 本地有通过 worktree 级 `core.excludesFile` 忽略的 `local.txt`，
    // 主干新增同名跟踪文件时绝不静默覆盖本地被忽略文件。
    let w2_exclude = lab.path("w2-exclude");
    std::fs::write(&w2_exclude, "local.txt\n").unwrap();
    git(
        &lab,
        &w2.path,
        &[
            "config",
            "--worktree",
            "core.excludesFile",
            w2_exclude.to_str().unwrap(),
        ],
    );
    std::fs::write(w2.path.join("local.txt"), "precious-local-ignored\n").unwrap();
    let lower_m21 = aigit_readfs::read_lower(&w2.layer).unwrap().unwrap();
    lab.write("w1/local.txt", "main-local\n");
    aigit(&lab, &w1, &["land"]);
    let main_m21 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until("m21 spread finishes", Duration::from_secs(15), || {
        let st = aigit(&lab, &w2.path, &["status"]);
        st["catch_up_error"].is_string() || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main_m21
    });
    assert_eq!(
        std::fs::read_to_string(w2.path.join("local.txt")).unwrap(),
        "precious-local-ignored\n",
        "M21-3：本地被忽略文件绝不能被主干覆盖"
    );
    assert_eq!(
        aigit_readfs::read_lower(&w2.layer).unwrap().unwrap(),
        lower_m21
    );
}

/// S12：目录白名单（删空目录并落地后再跟主干）、僵尸文件白名单（双方删 x 后主干建 x/b.txt）、
/// 以及 `aigit sync` 后继续编辑旧改动文件时跟无关提交，全部顺畅通过。
#[test]
fn s12_dir_whiteout_zombie_whiteout_and_post_sync_edit_all_follow() {
    if !fuse_or_skip("s12_dir_whiteout_zombie_whiteout_and_post_sync_edit_all_follow") {
        return;
    }
    let lab = Scratch::new("s12-whiteouts");
    let mut cleanup = MountCleanup {
        layers: Vec::new(),
        root: lab.root.clone(),
    };
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    // 1. 8a：w2 删 `d/a.txt` + `rmdir d` 并落地 (m1)，w1 改无关 `other.txt` 并落地 (m2)。
    std::fs::remove_file(w2.path.join("d/a.txt")).unwrap();
    std::fs::remove_dir(w2.path.join("d")).unwrap();
    aigit(&lab, &w2.path, &["land"]);
    lab.write("w1/other.txt", "o1\n");
    aigit(&lab, &w1, &["land"]);
    let m2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until(
        "w2 follows after dir delete",
        Duration::from_secs(30),
        || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == m2,
    );
    assert!(aigit_readfs::changes(&w2.layer).unwrap().deleted.is_empty());

    // 2. 8b：双方删 `x`，w2 跟上 m3 后无僵尸白名单，随后 w1 建目录 `x/b.txt` (m4)，w2 顺利跟上。
    std::fs::remove_file(w2.path.join("x")).unwrap();
    std::fs::remove_file(w1.join("x")).unwrap();
    aigit(&lab, &w1, &["land"]);
    let m3 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until("w2 follows delete x", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == m3
    });
    assert!(
        aigit_readfs::changes(&w2.layer).unwrap().deleted.is_empty(),
        "僵尸白名单 x 必须已被清掉"
    );
    lab.write("w1/x/b.txt", "xb\n");
    aigit(&lab, &w1, &["land"]);
    let m4 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until(
        "w2 follows dir x/b.txt",
        Duration::from_secs(30),
        || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == m4,
    );
    assert_eq!(
        std::fs::read_to_string(w2.path.join("x/b.txt")).unwrap(),
        "xb\n"
    );

    // 3. `aigit sync` 吸进 `run.sh` 更新后继续编辑 `run.sh`，主干改无关 `other.txt` (m6) 时仍应跟上。
    aigit(&lab, &w2.path, &["hold", "--key", "edit", "--for", "60"]);
    lab.write("w1/run.sh", "#!/bin/sh\necho synced\n");
    aigit(&lab, &w1, &["land"]);
    aigit(&lab, &w2.path, &["sync"]);
    std::fs::write(w2.path.join("run.sh"), "#!/bin/sh\necho my-edit\n").unwrap();
    aigit(&lab, &w2.path, &["publish"]);
    aigit(&lab, &w2.path, &["hold", "--key", "edit", "--release"]);

    lab.write("w1/other.txt", "o6\n");
    aigit(&lab, &w1, &["land"]);
    let m6 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until(
        "w2 follows keeping post-sync edit",
        Duration::from_secs(30),
        || git(&lab, &w2.path, &["rev-parse", "HEAD"]) == m6,
    );
    assert_eq!(
        std::fs::read_to_string(w2.path.join("other.txt")).unwrap(),
        "o6\n"
    );
    assert_eq!(
        std::fs::read_to_string(w2.path.join("run.sh")).unwrap(),
        "#!/bin/sh\necho my-edit\n"
    );
}
