//! 标准输出接到已关掉的管道时安静退出（退出码 141，不 panic）。

mod common;

use common::World;
use std::path::Path;
use std::process::{Command, Stdio};

fn run_into_closed_pipe(w: &World, dir: &Path, args: &[&str], stdin: Option<&str>) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut cmd = Command::new(common::UPSTREAM);
    cmd.current_dir(dir)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(writer)
        .stderr(Stdio::piped());
    for (k, v) in &w.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(text) = stdin {
        aigit_plugin_kit::testing::write_stdin(child.stdin.take().unwrap(), text.as_bytes());
    }
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{args:?}: {err}");
    assert!(err.is_empty(), "{args:?}: {err}");
    assert_eq!(out.status.code(), Some(141), "{args:?}");
}

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let w = World::new("closed-pipe");
    let a = w.machine("alpha");
    for args in [&["status"][..], &["status", "--json"]] {
        run_into_closed_pipe(&w, &a.repo, args, None);
    }
    // `pre-land` 输出决策 JSON 时也走 out::line，管道关闭后安静退出 141。
    run_into_closed_pipe(
        &w,
        &a.repo,
        &["pre-land"],
        Some(r#"{"entry":1,"reverts":"deadbeef"}"#),
    );
}
