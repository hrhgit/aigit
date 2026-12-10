//! 一条命令建好能用的写时复制目录：`aigit-readfs cow connect` 与 `cow unmount`。
//! 不写任何配置就能用，用起来和 `aigit connect` 建的普通目录一样，出错自动回滚，支持卸载与重挂。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use common::{
    MountCleanup, Scratch, aigit, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    init_cow_repo, mounted, mounts_under, parse_json as json, readfs, wait_until,
};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// 零配置一条命令 `cow connect <路径>`：建好即挂好即被 aigit 认得；
/// `status`、`publish`、`dirs`、别处落地自动跟主干、自己的改动 `land` 全正常。
#[test]
fn cow_connect_creates_ready_workdir_with_zero_config() {
    if !fuse_or_skip("cow_connect_creates_ready_workdir_with_zero_config") {
        return;
    }
    let lab = Scratch::new("cow-connect");
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    assert!(mounted(&w2.path));

    let dirs = aigit(&lab, &repo, &["dirs"]);
    assert!(
        dirs["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"].as_str() == w2.path.to_str())
    );
    assert_eq!(aigit(&lab, &w2.path, &["status"])["behind"], false);
    assert_eq!(git(&lab, &w2.path, &["status", "--porcelain"]), "");

    std::fs::write(w2.path.join("mine.txt"), "from w2\n").unwrap();
    assert!(aigit(&lab, &w2.path, &["publish"])["published"].is_string());

    let start = git(&lab, &w2.path, &["rev-parse", "HEAD"]);
    lab.write("w1/other.txt", "two from w1\n");
    lab.write("w1/d/added.txt", "added\n");
    aigit(&lab, &w1, &["land"]);
    let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_until("w2 follows main", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main
    });
    assert_eq!(
        std::fs::read_to_string(w2.path.join("other.txt")).unwrap(),
        "two from w1\n"
    );
    assert_eq!(
        std::fs::read_to_string(w2.path.join("d/added.txt")).unwrap(),
        "added\n"
    );
    assert_eq!(
        aigit(&lab, &w2.path, &["status"])["caught_up_from"],
        start.as_str()
    );
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().changed,
        [".git", "mine.txt"]
    );

    aigit(&lab, &w2.path, &["land"]);
    common::settle_repo(&lab, &repo);
    let main2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_ne!(main2, main);
    assert_eq!(
        git(&lab, &repo, &["show", &format!("{main2}:mine.txt")]),
        "from w2"
    );
    cow_unmount(&lab, &w2.layer);
    assert!(!mounted(&w2.path));
}

/// 经工作目录路径卸载与重挂（不传 `--layer`/`--lower`/`--mountpoint`），并在目录内省略 `--layer` 查 `status`。
#[test]
fn cow_connect_unmount_remount_and_status_by_workdir_path() {
    if !fuse_or_skip("cow_connect_unmount_remount_and_status_by_workdir_path") {
        return;
    }
    let lab = Scratch::new("cow-connect-remount");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    let mut um = readfs();
    um.current_dir(&repo).args(["cow", "unmount"]).arg(&w2.path);
    let um_json = json(&env(&lab, &mut um).output().unwrap());
    assert_eq!(um_json["ok"], true, "{um_json}");
    assert_eq!(um_json["unmounted"], true, "{um_json}");
    assert!(!mounted(&w2.path));

    let mut remount = readfs();
    remount
        .current_dir(&repo)
        .args(["cow", "mount"])
        .arg(&w2.path)
        .stdout(std::process::Stdio::piped());
    let mut child = env(&lab, &mut remount).spawn().unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["mountpoint"], w2.path.to_str().unwrap(), "{ready}");
    assert!(mounted(&w2.path));

    let mut st_cmd = readfs();
    st_cmd.arg("-C").arg(&w2.path).args(["cow", "status"]);
    let st_json = json(&env(&lab, &mut st_cmd).output().unwrap());
    assert_eq!(st_json["layer"], w2.layer.to_str().unwrap(), "{st_json}");
    assert_eq!(
        st_json["mountpoint"],
        w2.path.to_str().unwrap(),
        "{st_json}"
    );

    let mut um2 = readfs();
    um2.current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    assert!(env(&lab, &mut um2).output().unwrap().status.success());
    assert!(child.wait().unwrap().success());
    assert!(!mounted(&w2.path));
}

/// 经 `aigit readfs cow connect` 转发也能一条命令建好且不卡住标准输出管道；保留名拒绝。
#[test]
fn cow_connect_works_via_aigit_readfs_subcommand_and_validates_names() {
    if !fuse_or_skip("cow_connect_works_via_aigit_readfs_subcommand_and_validates_names") {
        return;
    }
    let lab = Scratch::new("cow-connect-via-aigit");
    let repo = init_cow_repo(&lab);
    for bad in ["main", "Main", "v", "v/1", "cand", "abandoned"] {
        let mut cmd = readfs();
        cmd.current_dir(&repo)
            .args(["cow", "connect"])
            .arg(lab.path("bad-dir"))
            .args(["--name", bad]);
        let out = env(&lab, &mut cmd).output().unwrap();
        assert!(!out.status.success(), "应拒绝保留名 {bad}");
        assert_eq!(json(&out)["error"], "name");
        assert!(!lab.path("bad-dir").exists());
    }

    let aigit_bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let w = lab.path("via-aigit");
    let mut cmd = Command::new(aigit_bin);
    cmd.current_dir(&repo)
        .args(["readfs", "cow", "connect"])
        .arg(&w)
        .args(["--name", "custom"]);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = json(&out);
    assert_eq!(said["branch"], "aigit/custom", "{said}");
    let mut cleanup = MountCleanup::new(lab.root.clone());
    cleanup
        .layers
        .push(PathBuf::from(said["layer"].as_str().unwrap()));
    assert!(mounted(&w.canonicalize().unwrap()));
    assert_eq!(
        std::fs::read_to_string(w.join("other.txt")).unwrap(),
        "o0\n"
    );
}

/// 失败时（如目标非空、分支已存在）拒绝并回滚，不留半成品工作树或残留挂载。
#[test]
fn cow_connect_refuses_non_empty_and_duplicate_branch_cleanly() {
    if !fuse_or_skip("cow_connect_refuses_non_empty_and_duplicate_branch_cleanly") {
        return;
    }
    let lab = Scratch::new("cow-connect-err");
    let repo = init_cow_repo(&lab);

    lab.write("nonempty/keep.txt", "stay\n");
    let mut cmd = readfs();
    cmd.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(lab.path("nonempty"));
    let out = env(&lab, &mut cmd).output().unwrap();
    assert_eq!(json(&out)["error"], "busy");
    assert_eq!(lab.read("nonempty/keep.txt"), "stay\n");

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    let w1_dup = lab.path("w1-dup");
    let mut dup = readfs();
    dup.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w1_dup)
        .args(["--name", "w1"]);
    assert!(!env(&lab, &mut dup).output().unwrap().status.success());
    assert!(!mounted(&w1_dup) && mounted(&w1.path));
    drop(cleanup);
    assert!(mounts_under(&lab.root).is_empty());
}
