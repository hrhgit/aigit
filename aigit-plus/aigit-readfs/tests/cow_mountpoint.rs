//! 写时复制的挂载点与控制套接字：支持挂到指定路径、挂载期间活记录存在 `<layer>/control`、
//! 换了 `$TMPDIR` 也能找到活挂载并在线换下层、强杀后的残留挂载点可清理和重挂。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{Scratch, fuse_or_skip, mounted, readfs};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

fn lab(tag: &str) -> Scratch {
    let lab = Scratch::new(tag);
    lab.write("lower/a.txt", "a1\n");
    lab.write("lower/sub/b.txt", "b1\n");
    lab.write("lower2/a.txt", "a2\n");
    lab.write("lower2/sub/b.txt", "b1\n");
    lab.write("lower2/new.txt", "new\n");
    lab
}

/// 挂到指定路径：内容可读可写，活记录存在 `<layer>/control`（不写 `<layer>/mountpoint`），
/// 另一进程换了 `$TMPDIR` 仍能找到活挂载并在线换下层；卸载后按需重新指定或用默认槽位挂上。
#[test]
fn explicit_mountpoint_and_swap_work_across_different_tmpdir() {
    if !fuse_or_skip("explicit_mountpoint_and_swap_work_across_different_tmpdir") {
        return;
    }
    let lab = lab("mp-explicit");
    let mp = lab.path("worktree");
    let layer = lab.path("layer");
    let tmp_a = lab.path("tmp-a");
    let tmp_b = lab.path("tmp-b");
    std::fs::create_dir_all(&tmp_a).unwrap();
    std::fs::create_dir_all(&tmp_b).unwrap();

    let mut child = readfs()
        .env("TMPDIR", &tmp_a)
        .args(["cow", "mount", "--lower"])
        .arg(lab.path("lower"))
        .arg("--layer")
        .arg(&layer)
        .arg("--mountpoint")
        .arg(&mp)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let mp_canon = mp.canonicalize().unwrap();
    assert_eq!(ready["mountpoint"], mp_canon.to_str().unwrap(), "{ready}");
    assert!(mounted(&mp_canon));
    assert!(
        !layer.join("mountpoint").exists(),
        "不再写 <layer>/mountpoint"
    );
    assert_eq!(
        aigit_readfs::read_mountpoint(&layer).unwrap(),
        Some(mp_canon.clone())
    );
    assert_eq!(aigit_readfs::cow_mountpoint(&layer).unwrap(), mp_canon);

    std::fs::write(mp_canon.join("mine.txt"), "mine\n").unwrap();

    // 换一个完全不同的 TMPDIR：status 看得到挂载点，swap 找得到控制套接字并在线换下层。
    let status = readfs()
        .env("TMPDIR", &tmp_b)
        .args(["cow", "status", "--layer"])
        .arg(&layer)
        .output()
        .unwrap();
    assert!(status.status.success());
    let st: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(st["mountpoint"], mp_canon.to_str().unwrap(), "{st}");
    assert_eq!(st["changed"], serde_json::json!(["mine.txt"]), "{st}");

    let swap = readfs()
        .env("TMPDIR", &tmp_b)
        .args(["cow", "swap", "--layer"])
        .arg(&layer)
        .arg("--lower")
        .arg(lab.path("lower2"))
        .args(["--path", "a.txt", "--path", "new.txt"])
        .output()
        .unwrap();
    assert!(
        swap.status.success(),
        "{}{}",
        String::from_utf8_lossy(&swap.stdout),
        String::from_utf8_lossy(&swap.stderr)
    );
    let sw: Value = serde_json::from_slice(&swap.stdout).unwrap();
    assert_eq!(sw["mounted"], true, "{sw}");
    assert_eq!(
        std::fs::read_to_string(mp_canon.join("a.txt")).unwrap(),
        "a2\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp_canon.join("new.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp_canon.join("mine.txt")).unwrap(),
        "mine\n"
    );

    // 卸载后活记录清除，不再残留 <layer>/mountpoint；重新指定同一路径或用默认槽位都能看到层内改动。
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    assert!(child.wait().unwrap().success());
    assert!(!mounted(&mp_canon));
    assert!(!layer.join("control").exists());
    assert!(!layer.join("mountpoint").exists());
    assert_eq!(aigit_readfs::read_mountpoint(&layer).unwrap(), None);

    let remount = Mount::cow_at(lab.path("lower2"), &layer, &mp_canon).unwrap();
    assert_eq!(remount.mountpoint(), mp_canon);
    assert_eq!(
        std::fs::read_to_string(remount.mountpoint().join("mine.txt")).unwrap(),
        "mine\n"
    );
    remount.unmount().unwrap();
}

/// 默认挂载点（没给 `--mountpoint`）的活记录存在 `<layer>/control`：换了 `$TMPDIR` 的进程照样能在线 `swap`；
/// 卸载后不再记住旧 `$TMPDIR`，下次 `cow run` 在当前 `$TMPDIR` 下挑槽位。
#[test]
fn default_mountpoint_and_long_layer_path_work_across_different_tmpdir() {
    if !fuse_or_skip("default_mountpoint_and_long_layer_path_work_across_different_tmpdir") {
        return;
    }
    let lab = lab("mp-tmpdir");
    // 故意造一个超过 100 字节的深层目录，测控制套接字回退后仍记录在 `<layer>/control`。
    let deep = lab.path("very-long-nested-directory-segment-one/very-long-nested-directory-segment-two/very-long-nested-directory-segment-three/layer");
    let tmp_a = lab.path("tmp-a");
    let tmp_b = lab.path("tmp-b");
    std::fs::create_dir_all(&tmp_a).unwrap();
    std::fs::create_dir_all(&tmp_b).unwrap();

    let mut child = readfs()
        .env("TMPDIR", &tmp_a)
        .args(["cow", "mount", "--lower"])
        .arg(lab.path("lower"))
        .arg("--layer")
        .arg(&deep)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let mp = PathBuf::from(ready["mountpoint"].as_str().unwrap());
    assert!(mounted(&mp));

    let swap = readfs()
        .env("TMPDIR", &tmp_b)
        .args(["cow", "swap", "--layer"])
        .arg(&deep)
        .arg("--lower")
        .arg(lab.path("lower2"))
        .args(["--path", "a.txt", "--path", "new.txt"])
        .output()
        .unwrap();
    assert!(
        swap.status.success(),
        "{}{}",
        String::from_utf8_lossy(&swap.stdout),
        String::from_utf8_lossy(&swap.stderr)
    );
    let sw: Value = serde_json::from_slice(&swap.stdout).unwrap();
    assert_eq!(sw["mounted"], true, "{sw}");
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "a2\n");

    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    assert!(child.wait().unwrap().success());
    assert!(!mounted(&mp));

    // 卸载后用 tmp_b 再次 cow run（不传 --mountpoint）：在当前 tmp_b 下挑默认槽位，且保留换下层结果。
    assert!(!deep.join("control").exists());
    assert!(!deep.join("mountpoint").exists());
    let run = readfs()
        .env("TMPDIR", &tmp_b)
        .args(["cow", "run", "--layer"])
        .arg(&deep)
        .args([
            "--",
            "sh",
            "-c",
            "printf '%s|%s' \"$AIGIT_READFS_MOUNT\" \"$(cat a.txt)\"",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let tmp_b_canon = tmp_b.canonicalize().unwrap();
    assert!(
        stdout.starts_with(tmp_b_canon.to_str().unwrap()) && stdout.contains("|a2"),
        "期望在 tmp_b 下挂默认槽位并读到 a2，实际输出：{stdout}"
    );
}

/// 指定挂载点不是空目录、已被另一层挂着、或套在下层/层目录里时必须拒绝。
#[test]
fn explicit_mountpoint_rejects_non_empty_busy_and_nested() {
    if !fuse_or_skip("explicit_mountpoint_rejects_non_empty_busy_and_nested") {
        return;
    }
    let lab = lab("mp-refuse");
    lab.write("occupied/existing.txt", "keep\n");
    let err = Mount::cow_at(lab.path("lower"), lab.path("layer1"), lab.path("occupied"))
        .err()
        .unwrap();
    assert_eq!(err.code, "busy", "{}", err.message);
    assert_eq!(lab.read("occupied/existing.txt"), "keep\n");

    let mp = lab.path("shared-mp");
    let first = Mount::cow_at(lab.path("lower"), lab.path("layer1"), &mp).unwrap();
    let err = Mount::cow_at(lab.path("lower"), lab.path("layer2"), &mp)
        .err()
        .unwrap();
    assert_eq!(err.code, "busy", "{}", err.message);
    first.unmount().unwrap();

    // 挂载点套在下层或层目录里时拒绝。
    let err = Mount::cow_at(
        lab.path("lower"),
        lab.path("layer3"),
        lab.path("lower/nested-mp"),
    )
    .err()
    .unwrap();
    assert_eq!(err.code, "mount", "{}", err.message);

    let err = Mount::cow_at(
        lab.path("lower"),
        lab.path("layer4"),
        lab.path("layer4/nested-mp"),
    )
    .err()
    .unwrap();
    assert_eq!(err.code, "mount", "{}", err.message);
}

/// 指定挂载点被 SIGKILL 后残留：`clean` 和下次挂载都能清掉并重新挂上。
#[test]
fn killed_explicit_mount_is_cleaned_by_clean_and_remount() {
    if !fuse_or_skip("killed_explicit_mount_is_cleaned_by_clean_and_remount") {
        return;
    }
    let lab = lab("mp-kill");
    let mp = lab.path("wt");
    let layer = lab.path("layer");

    let spawn_and_kill = || {
        let mut child = readfs()
            .args(["cow", "mount", "--lower"])
            .arg(lab.path("lower"))
            .arg("--layer")
            .arg(&layer)
            .arg("--mountpoint")
            .arg(&mp)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ready["ok"], true, "{ready}");
        let mp_canon = PathBuf::from(ready["mountpoint"].as_str().unwrap());
        assert!(mounted(&mp_canon));
        // 先读一遍把根节点属性放进 60 秒 FUSE 内核缓存，再强杀：clean 仍必须认出 ENOTCONN。
        assert_eq!(
            std::fs::read_to_string(mp_canon.join("a.txt")).unwrap(),
            "a1\n"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(mounted(&mp_canon), "SIGKILL 后残留挂载点应在");
        mp_canon
    };

    // 第一次：由 `aigit-readfs clean` 清理。
    let mp_canon = spawn_and_kill();
    let out = readfs().arg("clean").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cleaned: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        cleaned["cleaned"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(mp_canon.to_str().unwrap())),
        "clean 应卸掉指定路径上的残留挂载：{cleaned}"
    );
    assert!(!mounted(&mp_canon));

    // 第二次：直接重挂自动清残留。
    let _ = spawn_and_kill();
    aigit_plugin_kit::testing::wait_until(
        "dead fuse returns error",
        Duration::from_secs(5),
        || std::fs::read_dir(&mp_canon).is_err(),
    );
    let remount = Mount::cow_at(lab.path("lower"), &layer, &mp_canon).unwrap();
    assert_eq!(remount.mountpoint(), mp_canon);
    assert_eq!(
        std::fs::read_to_string(remount.mountpoint().join("a.txt")).unwrap(),
        "a1\n"
    );
    remount.unmount().unwrap();
}
