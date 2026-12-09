//! 一条命令建好能用的写时复制目录：`aigit-readfs cow connect` 与 `cow unmount`。
//! 不写任何配置就能用，用起来和 `aigit connect` 建的普通目录一样（status、publish、land、
//! 自动跟主干、dirs），出错自动回滚，支持卸载与重挂。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use common::{Scratch, fuse_or_skip, mounted, readfs};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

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

fn repo(lab: &Scratch) -> PathBuf {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    lab.write("repo/f1.txt", "one\n");
    lab.write("repo/f2.txt", "two\n");
    lab.write("repo/sub/s.txt", "s\n");
    git(lab, &repo, &["add", "-A"]);
    git(lab, &repo, &["commit", "-q", "-m", "init"]);
    aigit(lab, &repo, &["init"]);
    repo
}

/// 保证测试结束或 panic 时都把后台挂着的写时复制目录卸掉，不漏挂载。
struct CowGuard {
    layer: PathBuf,
}

impl Drop for CowGuard {
    fn drop(&mut self) {
        let _ = readfs()
            .args(["cow", "unmount", "--layer"])
            .arg(&self.layer)
            .output();
    }
}

/// 零配置一条命令 `cow connect <路径>`：建好即挂好即被 aigit 认得；
/// `status`、`publish`、`dirs`、别处落地自动跟主干、自己的改动 `land`、卸载与重挂全正常。
#[test]
fn cow_connect_creates_ready_workdir_with_zero_config() {
    if !fuse_or_skip("cow_connect_creates_ready_workdir_with_zero_config") {
        return;
    }
    let lab = Scratch::new("cow-connect");
    let repo = repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);

    let w2 = lab.path("w2");
    let mut cmd = readfs();
    cmd.current_dir(&repo).args(["cow", "connect"]).arg(&w2);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow connect failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = json(&out);
    assert_eq!(said["ok"], true, "{said}");
    assert_eq!(said["branch"], "aigit/w2", "{said}");
    let w2_canon = w2.canonicalize().unwrap();
    assert_eq!(said["path"], w2_canon.to_str().unwrap(), "{said}");
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    let _guard = CowGuard {
        layer: layer.clone(),
    };
    assert!(mounted(&w2_canon));

    // 不用再手动 sync：`aigit dirs`、`aigit status` 立即可用。
    let dirs = aigit(&lab, &repo, &["dirs"]);
    assert!(
        dirs["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"].as_str() == w2_canon.to_str()),
        "aigit dirs 应包含新建的写时复制目录：{dirs}"
    );
    let st = aigit(&lab, &w2_canon, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(git(&lab, &w2_canon, &["status", "--porcelain"]), "");

    // 在 w2 里改自己的文件并 publish。
    std::fs::write(w2_canon.join("mine.txt"), "from w2\n").unwrap();
    let pub_out = aigit(&lab, &w2_canon, &["publish"]);
    assert!(pub_out["published"].is_string(), "{pub_out}");

    // w1 改共享文件并 land：w2 自动换下层跟主干，且上层只留 `.git` 和 `mine.txt`。
    let start = git(&lab, &w2_canon, &["rev-parse", "HEAD"]);
    lab.write("w1/f2.txt", "two from w1\n");
    lab.write("w1/sub/added.txt", "added\n");
    aigit(&lab, &w1, &["land"]);
    let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    aigit_plugin_kit::testing::wait_until("w2 follows main", Duration::from_secs(30), || {
        git(&lab, &w2_canon, &["rev-parse", "HEAD"]) == main
    });
    assert_eq!(
        std::fs::read_to_string(w2_canon.join("f2.txt")).unwrap(),
        "two from w1\n"
    );
    assert_eq!(
        std::fs::read_to_string(w2_canon.join("sub/added.txt")).unwrap(),
        "added\n"
    );
    let st = aigit(&lab, &w2_canon, &["status"]);
    assert_eq!(st["caught_up_from"], start.as_str(), "{st}");
    let changes = aigit_readfs::changes(&layer).unwrap();
    assert_eq!(changes.changed, [".git", "mine.txt"], "{changes:?}");

    // w2 自己也能正常 land 到主干。
    aigit(&lab, &w2_canon, &["land"]);
    let main2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_ne!(main2, main);
    assert_eq!(
        git(&lab, &repo, &["show", &format!("{main2}:mine.txt")]),
        "from w2"
    );

    // 经工作目录路径卸载（不给 --layer），确认干净卸载。
    let mut um = readfs();
    um.current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2_canon);
    let um_out = env(&lab, &mut um).output().unwrap();
    assert!(
        um_out.status.success(),
        "{}",
        String::from_utf8_lossy(&um_out.stderr)
    );
    let um_json = json(&um_out);
    assert_eq!(um_json["ok"], true, "{um_json}");
    assert_eq!(um_json["unmounted"], true, "{um_json}");
    assert!(!mounted(&w2_canon));

    // 卸载后可只凭工作目录路径重挂（不传 --layer/--lower/--mountpoint），并在目录内省略 --layer 查 status。
    let mut remount = readfs();
    remount
        .current_dir(&repo)
        .args(["cow", "mount"])
        .arg(&w2_canon)
        .stdout(std::process::Stdio::piped());
    let mut child = env(&lab, &mut remount).spawn().unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["mountpoint"], w2_canon.to_str().unwrap(), "{ready}");
    assert!(mounted(&w2_canon));

    let mut st_cmd = readfs();
    st_cmd.arg("-C").arg(&w2_canon).args(["cow", "status"]);
    let st_out = env(&lab, &mut st_cmd).output().unwrap();
    assert!(st_out.status.success());
    let st_json = json(&st_out);
    assert_eq!(st_json["layer"], layer.to_str().unwrap(), "{st_json}");
    assert_eq!(
        st_json["mountpoint"],
        w2_canon.to_str().unwrap(),
        "{st_json}"
    );

    let mut um2 = readfs();
    um2.current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2_canon);
    assert!(env(&lab, &mut um2).output().unwrap().status.success());
    assert!(child.wait().unwrap().success());
    assert!(!mounted(&w2_canon));
}

/// 经 `aigit readfs cow connect` 转发也能一条命令建好且不卡住标准输出管道。
#[test]
fn cow_connect_works_via_aigit_readfs_subcommand_and_validates_names() {
    if !fuse_or_skip("cow_connect_works_via_aigit_readfs_subcommand_and_validates_names") {
        return;
    }
    let lab = Scratch::new("cow-connect-via-aigit");
    let repo = repo(&lab);

    // 保留名字（main/v/cand/abandoned，不分大小写）照 aigit connect 拒绝，错误码 name。
    for bad in ["main", "Main", "v", "v/1", "cand", "abandoned"] {
        let mut cmd = readfs();
        cmd.current_dir(&repo)
            .args(["cow", "connect"])
            .arg(lab.path("bad-dir"))
            .args(["--name", bad]);
        let out = env(&lab, &mut cmd).output().unwrap();
        assert!(!out.status.success(), "应拒绝保留名 {bad}");
        let said = json(&out);
        assert_eq!(said["error"], "name", "{bad}: {said}");
        assert!(!lab.path("bad-dir").exists());
    }

    // 经 `aigit readfs cow connect` 调用，确认 `.output()` 不会因后台挂载进程继承管道而卡住。
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_aigit-readfs"))
        .parent()
        .unwrap();
    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(old) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&old));
    }
    let joined = std::env::join_paths(paths).unwrap();
    let aigit_bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let w = lab.path("via-aigit");
    let mut cmd = Command::new(aigit_bin);
    cmd.current_dir(&repo)
        .env("PATH", joined)
        .args(["readfs", "cow", "connect"])
        .arg(&w)
        .args(["--name", "custom"]);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "aigit readfs cow connect failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = json(&out);
    assert_eq!(said["ok"], true, "{said}");
    assert_eq!(said["branch"], "aigit/custom", "{said}");
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    let _guard = CowGuard { layer };
    assert!(mounted(&w.canonicalize().unwrap()));
    assert_eq!(std::fs::read_to_string(w.join("f1.txt")).unwrap(), "one\n");
}

/// 失败时（如目标非空、分支已存在）拒绝并回滚，不留半成品工作树或残留挂载。
#[test]
fn cow_connect_refuses_non_empty_and_duplicate_branch_cleanly() {
    if !fuse_or_skip("cow_connect_refuses_non_empty_and_duplicate_branch_cleanly") {
        return;
    }
    let lab = Scratch::new("cow-connect-err");
    let repo = repo(&lab);

    lab.write("nonempty/keep.txt", "stay\n");
    let mut cmd = readfs();
    cmd.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(lab.path("nonempty"));
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(!out.status.success());
    let said = json(&out);
    assert_eq!(said["error"], "busy", "{said}");
    assert_eq!(lab.read("nonempty/keep.txt"), "stay\n");

    // 建一次 w1，再建同名分支 w1 应失败且不破坏已有 w1。
    let w1 = lab.path("w1");
    let mut cmd = readfs();
    cmd.current_dir(&repo).args(["cow", "connect"]).arg(&w1);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(out.status.success());
    let said = json(&out);
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    let _guard = CowGuard { layer };

    let w1_dup = lab.path("w1-dup");
    let mut cmd = readfs();
    cmd.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w1_dup)
        .args(["--name", "w1"]);
    let out = env(&lab, &mut cmd).output().unwrap();
    assert!(!out.status.success());
    assert!(!mounted(&w1_dup));
    assert!(mounted(&w1.canonicalize().unwrap()));
}
