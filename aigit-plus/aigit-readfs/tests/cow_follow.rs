//! 写时复制跟主干：按提交建下层、挂着换下层（只让内核丢掉改到的路径）、上层改过就不换、
//! 没挂着也能换，以及配成 `aigit.followCommand` 以后整个目录跟着主干走。没有 FUSE 时跳过
//! 要挂的那几个。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{Scratch, fuse_or_skip, readfs};
use serde_json::Value;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

/// 两份下层：`one` 有 `a.txt`、`d/b.txt`、`e/c.txt`；`two` 改了 `a.txt`、删了 `e/c.txt`、
/// 加了 `n/new.txt`。
fn two_lowers(tag: &str) -> Scratch {
    let lab = Scratch::new(tag);
    lab.write("one/a.txt", "a1\n");
    lab.write("one/d/b.txt", "b\n");
    lab.write("one/e/c.txt", "c\n");
    lab.write("two/a.txt", "a2 longer\n");
    lab.write("two/d/b.txt", "b\n");
    lab.write("two/n/new.txt", "new\n");
    std::fs::create_dir_all(lab.path("two/e")).unwrap();
    lab
}

const CHANGED: [&str; 3] = ["a.txt", "e/c.txt", "n/new.txt"];

#[test]
fn swapped_while_mounted_only_the_named_paths_change() {
    if !fuse_or_skip("swapped_while_mounted_only_the_named_paths_change") {
        return;
    }
    let lab = two_lowers("swap-mounted");
    let mount = Mount::cow(lab.path("one"), lab.path("layer")).unwrap();
    let mp = mount.mountpoint().to_path_buf();
    // 读一遍，内核留着页缓存；先打开一个读着的句柄。
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "a1\n");
    assert!(
        !mp.join("n/new.txt").exists(),
        "a miss the kernel may remember"
    );
    let mut held = std::fs::File::open(mp.join("e/c.txt")).unwrap();
    std::fs::write(mp.join("mine.txt"), "mine\n").unwrap();
    // 打开来写、没改：上层有了一份和下层一样的副本。
    std::fs::OpenOptions::new()
        .append(true)
        .open(mp.join("d/b.txt"))
        .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(mp.join("a.txt"))
        .unwrap();
    assert!(lab.path("layer/tree/a.txt").exists());

    let said =
        aigit_readfs::swap(&lab.path("layer"), &lab.path("two"), None, &paths(&CHANGED)).unwrap();
    assert_eq!(said["mounted"], true, "{said}");
    assert_eq!(said["dropped"], serde_json::json!(["a.txt"]), "{said}");
    assert_eq!(
        std::fs::read_to_string(mp.join("a.txt")).unwrap(),
        "a2 longer\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join("n/new.txt")).unwrap(),
        "new\n"
    );
    assert!(!mp.join("e/c.txt").exists());
    assert_eq!(
        std::fs::read_to_string(mp.join("mine.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(std::fs::read_to_string(mp.join("d/b.txt")).unwrap(), "b\n");
    let mut text = String::new();
    held.read_to_string(&mut text).unwrap();
    assert_eq!(text, "c\n", "what was open stays open");
    assert_eq!(
        aigit_readfs::read_lower(&lab.path("layer")).unwrap(),
        Some(lab.path("two").canonicalize().unwrap())
    );
    assert_eq!(lab.read("one/a.txt"), "a1\n", "the lower is not written");
    mount.unmount().unwrap();
}

#[test]
fn a_path_changed_in_the_layer_stops_the_whole_swap() {
    if !fuse_or_skip("a_path_changed_in_the_layer_stops_the_whole_swap") {
        return;
    }
    let lab = two_lowers("swap-refused");
    let mount = Mount::cow(lab.path("one"), lab.path("layer")).unwrap();
    let mp = mount.mountpoint().to_path_buf();
    std::fs::write(mp.join("a.txt"), "mine\n").unwrap();
    std::fs::remove_dir_all(mp.join("e")).unwrap();
    let e = aigit_readfs::swap(&lab.path("layer"), &lab.path("two"), None, &paths(&CHANGED))
        .unwrap_err();
    assert_eq!(e.code, "conflict", "{}", e.message);
    assert!(
        e.message.contains("a.txt") && e.message.contains("e/c.txt"),
        "{}",
        e.message
    );
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "mine\n");
    assert!(!mp.join("n").exists(), "not swapped");
    assert_eq!(
        aigit_readfs::read_lower(&lab.path("layer")).unwrap(),
        Some(lab.path("one").canonicalize().unwrap())
    );
    mount.unmount().unwrap();
}

#[test]
fn swapped_while_not_mounted_the_next_mount_has_it() {
    if !fuse_or_skip("swapped_while_not_mounted_the_next_mount_has_it") {
        return;
    }
    let lab = two_lowers("swap-offline");
    let mount = Mount::cow(lab.path("one"), lab.path("layer")).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(mount.mountpoint().join("a.txt"))
        .unwrap();
    mount.unmount().unwrap();
    let out = readfs()
        .args(["cow", "swap", "--layer"])
        .arg(lab.path("layer"))
        .arg("--lower")
        .arg(lab.path("two"))
        .args(CHANGED.iter().flat_map(|p| ["--path", p]))
        .output()
        .unwrap();
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(said["mounted"], false, "{said}");
    assert!(
        !lab.path("layer/tree/a.txt").exists(),
        "the copy is dropped"
    );
    let mount = Mount::cow(lab.path("two"), lab.path("layer")).unwrap();
    assert_eq!(
        std::fs::read_to_string(mount.mountpoint().join("a.txt")).unwrap(),
        "a2 longer\n"
    );
    mount.unmount().unwrap();
}

/// 一个隔开的 git：不读这台机器的配置。
fn git(lab: &Scratch, dir: &Path, args: &[&str]) -> String {
    let out = env(lab, Command::new("git").current_dir(dir).args(args))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn env<'a>(lab: &Scratch, cmd: &'a mut Command) -> &'a mut Command {
    let config = lab.path("gitconfig");
    if !config.exists() {
        lab.write(
            "gitconfig",
            "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n",
        );
    }
    cmd.env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("AIGIT_DIR")
}

fn repo(lab: &Scratch) -> PathBuf {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    lab.write("repo/f1.txt", "one\n");
    lab.write("repo/f2.txt", "two\n");
    lab.write("repo/sub/s.txt", "s\n");
    lab.write("repo/run.sh", "#!/bin/sh\necho hi\n");
    use std::os::unix::fs::PermissionsExt;
    let exe = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(repo.join("run.sh"), exe).unwrap();
    std::os::unix::fs::symlink("f1.txt", repo.join("link")).unwrap();
    git(lab, &repo, &["add", "-A"]);
    git(lab, &repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn a_lower_is_built_from_a_commit_linking_what_did_not_change() {
    let lab = Scratch::new("lower-build");
    let repo = repo(&lab);
    let first = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/f2.txt", "two changed\n");
    git(&lab, &repo, &["commit", "-qam", "second"]);
    let build = |commit: &str, from: Option<&str>| {
        let mut cmd = readfs();
        cmd.args(["cow", "lower", "--repo"])
            .arg(&repo)
            .arg("--store")
            .arg(lab.path("store"));
        cmd.args(["--commit", commit]);
        if let Some(from) = from {
            cmd.args(["--from", from]);
        }
        json(&env(&lab, &mut cmd).output().unwrap())
    };
    let one = build(&first, None);
    assert_eq!(one["written"], 5, "{one}");
    let one_dir = PathBuf::from(one["lower"].as_str().unwrap());
    assert!(one_dir.join("run.sh").metadata().unwrap().mode() & 0o111 != 0);
    assert_eq!(
        std::fs::read_link(one_dir.join("link")).unwrap(),
        Path::new("f1.txt")
    );
    assert!(!one_dir.join(".git").exists());
    let two = build("HEAD", Some(&first));
    assert_eq!(
        (two["linked"].as_u64(), two["written"].as_u64()),
        (Some(4), Some(1)),
        "{two}"
    );
    let two_dir = PathBuf::from(two["lower"].as_str().unwrap());
    let ino = |p: PathBuf| p.metadata().unwrap().ino();
    assert_eq!(
        ino(one_dir.join("f1.txt")),
        ino(two_dir.join("f1.txt")),
        "linked"
    );
    assert_eq!(
        std::fs::read_to_string(two_dir.join("f2.txt")).unwrap(),
        "two changed\n"
    );
    assert_eq!(build("HEAD", None)["reused"], true);
}

fn aigit(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    let bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let mut cmd = Command::new(bin);
    let out = env(lab, cmd.current_dir(dir).arg("--json").args(args))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    json(&out)
}

/// 层建成工作树、挂着，配好 `aigit.followCommand`：别处落地以后，它跟上主干，上层里
/// 只有它自己的改动（打开来写却没改的副本被扔掉）。
#[test]
fn a_cow_work_directory_follows_main() {
    if !fuse_or_skip("a_cow_work_directory_follows_main") {
        return;
    }
    let lab = Scratch::new("cow-follow");
    let repo = repo(&lab);
    aigit(&lab, &repo, &["init"]);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let mut cmd = readfs();
    cmd.args(["cow", "init", "--repo"])
        .arg(&repo)
        .arg("--layer")
        .arg(lab.path("layer"));
    cmd.arg("--store")
        .arg(lab.path("store"))
        .args(["--branch", "aigit/w2"]);
    let init = json(&env(&lab, &mut cmd).output().unwrap());
    assert_eq!(init["ok"], true, "{init}");
    let lower = aigit_readfs::read_lower(&lab.path("layer"))
        .unwrap()
        .unwrap();
    let mount = Mount::cow(&lower, lab.path("layer")).unwrap();
    let w2 = mount.mountpoint().to_path_buf();
    assert_eq!(init["workdir"], w2.to_str().unwrap());
    assert_eq!(git(&lab, &w2, &["status", "--porcelain"]), "");
    aigit(&lab, &w2, &["sync"]);
    std::fs::write(w2.join("mine.txt"), "mine\n").unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(w2.join("f2.txt"))
        .unwrap();
    aigit(&lab, &w2, &["publish"]);
    let start = git(&lab, &w2, &["rev-parse", "HEAD"]);

    lab.write("w1/f2.txt", "two from w1\n");
    lab.write("w1/sub/new.txt", "new\n");
    std::fs::remove_file(w1.join("f1.txt")).unwrap();
    aigit(&lab, &w1, &["land"]);
    let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until("w2 to follow", Duration::from_secs(30), || {
        git(&lab, &w2, &["rev-parse", "HEAD"]) == main
    });
    assert_eq!(
        std::fs::read_to_string(w2.join("f2.txt")).unwrap(),
        "two from w1\n"
    );
    assert_eq!(
        std::fs::read_to_string(w2.join("sub/new.txt")).unwrap(),
        "new\n"
    );
    assert!(!w2.join("f1.txt").exists());
    assert_eq!(git(&lab, &w2, &["status", "--porcelain"]), "?? mine.txt");
    let st = aigit(&lab, &w2, &["status"]);
    assert_eq!(st["caught_up_from"], start.as_str(), "{st}");
    let changes = aigit_readfs::changes(&lab.path("layer")).unwrap();
    assert_eq!(changes.changed, [".git", "mine.txt"], "{changes:?}");
    assert_eq!(
        aigit_readfs::read_lower(&lab.path("layer"))
            .unwrap()
            .unwrap(),
        lab.path("store").canonicalize().unwrap().join(&main)
    );
    mount.unmount().unwrap();

    // 卸载后若直接调用 `cow follow`，必须拒绝离线换下层，不让 `<layer>/lower` 和 HEAD 脱节。
    lab.write("w1/f2.txt", "three from w1\n");
    aigit(&lab, &w1, &["land"]);
    let main2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    let payload = serde_json::json!({
        "dir": repo.display().to_string(),
        "git_dir": repo.join(".git").display().to_string(),
        "head": main,
        "old_main": main,
        "new_main": main2,
        "tree": main2,
        "paths": ["f2.txt"],
    });
    let mut follow_cmd = readfs();
    follow_cmd
        .args(["cow", "follow", "--layer"])
        .arg(lab.path("layer"))
        .arg("--store")
        .arg(lab.path("store"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = env(&lab, &mut follow_cmd).spawn().unwrap();
    aigit_plugin_kit::testing::write_stdin(
        child.stdin.take().unwrap(),
        format!("{payload}\n").as_bytes(),
    );
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "未挂着时 cow follow 必须拒绝换下层");
    let err_json = json(&out);
    assert_eq!(err_json["error"], "unmounted", "{err_json}");
    assert_eq!(
        aigit_readfs::read_lower(&lab.path("layer"))
            .unwrap()
            .unwrap(),
        lab.path("store").canonicalize().unwrap().join(&main),
        "未挂着时不能改写层目录记着的下层"
    );
}
