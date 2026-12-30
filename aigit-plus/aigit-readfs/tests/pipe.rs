//! 标准输出接到已关掉的管道时安静退出（退出码 141，不 panic）；全局 `--json` 与 `-C`。

mod common;

use aigit_readfs::Mount;
use common::{CLEAN_PREFIX_ENV, Scratch, fuse_or_skip, mounted, readfs};
use std::path::Path;
use std::process::Stdio;

fn run_closed_pipe(args: &[&str], clean_prefix: Option<&Path>) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut cmd = readfs();
    if let Some(prefix) = clean_prefix {
        cmd.env(CLEAN_PREFIX_ENV, prefix);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let lab = Scratch::new("closed-pipe");
    let layer = lab.path("layer");
    std::fs::create_dir_all(&layer).unwrap();
    let layer_s = layer.to_str().unwrap();

    // 版本查询各平台都能用，cow status 只在 Linux 上返回成功结果。
    let mut commands = vec![&["--version"][..], &["--json", "--version"][..]];
    let cow_status = ["cow", "status", "--layer", layer_s];
    let cow_status_json = ["--json", "cow", "status", "--layer", layer_s];
    if cfg!(target_os = "linux") {
        commands.extend([cow_status.as_slice(), cow_status_json.as_slice()]);
    }
    for args in commands {
        let out = run_closed_pipe(args, None);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }

    if !fuse_or_skip("output_into_closed_pipe_exits_quietly_with_141") {
        return;
    }
    let dir_s = lab.root.to_str().unwrap();
    for args in [
        &["check"][..],
        &["--json", "check"][..],
        &["check", "--json"][..],
        &["clean"][..],
        &["run", "--dir", dir_s, "--", "true"][..],
    ] {
        let out = run_closed_pipe(args, Some(&lab.root));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }
}

/// `cow mount` 挂上后输出就绪行遇到 BrokenPipe 时，必须先干净卸载再以 141 退出。
#[test]
fn cow_mount_broken_pipe_unmounts_before_exiting_141() {
    if !fuse_or_skip("cow_mount_broken_pipe_unmounts_before_exiting_141") {
        return;
    }
    let lab = Scratch::new("cow-pipe");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");
    let layer = lab.path("layer");

    // 同一个层每次挂到同一个挂载点：先挂一次拿到确定的挂载点路径。
    let probe = Mount::cow(&lower, &layer).unwrap();
    let mp = probe.mountpoint().to_path_buf();
    drop(probe);
    assert!(!mounted(&mp));
    // 删掉 whiteouts，后面用来确认 `cow mount` 真的走完了挂载再写就绪行。
    let _ = std::fs::remove_file(layer.join("whiteouts"));

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(&lower)
        .arg("--layer")
        .arg(&layer)
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.status.code(), Some(141));
    assert!(
        layer.join("whiteouts").is_file(),
        "应先挂载成功再在写就绪行时遇到 BrokenPipe"
    );
    assert!(
        !mounted(&mp),
        "BrokenPipe 后必须先卸载，不能留下活挂载点 {}",
        mp.display()
    );
    // 卸载且放锁后应可立即重新挂同一层。
    let again = Mount::cow(&lower, &layer).unwrap();
    assert_eq!(again.mountpoint(), mp);
    drop(again);
}

#[test]
fn accepts_global_json_and_dir_flags() {
    let lab = Scratch::new("global-flags");
    let layer = lab.path("layer");
    std::fs::create_dir_all(&layer).unwrap();
    for args in [
        vec![
            "--json",
            "cow",
            "status",
            "--layer",
            layer.to_str().unwrap(),
        ],
        vec![
            "cow",
            "status",
            "--json",
            "--layer",
            layer.to_str().unwrap(),
        ],
    ] {
        let out = readfs().args(&args).output().unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        if cfg!(target_os = "linux") {
            assert!(out.status.success(), "{args:?}: {json}");
            assert_eq!(json["ok"], true);
        } else {
            assert_eq!(out.status.code(), Some(125), "{args:?}: {json}");
            assert_eq!(json["ok"], false);
            assert_eq!(json["error"], "unsupported");
        }
    }

    if !fuse_or_skip("accepts_global_json_and_dir_flags") {
        return;
    }
    for args in [&["--json", "check"][..], &["check", "--json"][..]] {
        let out = readfs().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["ok"], true);
    }

    // `-C <dir>` 与 `run --dir` 不冲突，且切到指定目录。
    lab.write("sub/hello.txt", "hi\n");
    let out = readfs()
        .arg("-C")
        .arg(lab.path("sub"))
        .args(["--json", "run", "--", "cat", "hello.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "hi");
    let json: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["read"], serde_json::json!(["hello.txt"]));

    // 经 `aigit --json readfs check` 转发（用本工作区编出的 `aigit`，并把当前 `aigit-readfs` 放在 PATH 最前）。
    let aigit = aigit_test_kit::aigit_bin(aigit_test_kit::cargo_bin!("aigit-readfs"));
    let bin_dir = std::path::Path::new(aigit_test_kit::cargo_bin!("aigit-readfs"))
        .parent()
        .unwrap();
    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(old) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&old));
    }
    let joined = std::env::join_paths(paths).unwrap();
    let out = std::process::Command::new(aigit)
        .env("PATH", joined)
        .args(["--json", "readfs", "check"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit --json readfs check: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
}
