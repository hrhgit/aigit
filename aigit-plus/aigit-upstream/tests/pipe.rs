//! 管道连接与闭管退出测试：
//! - 标准输出接到已关掉的管道时安静退出（退出码 141，不 panic）；
//! - `PipeLink` 遇非 JSON 行或 `re: null` 立刻报 `protocol` 并附 stderr，stdout 写满时 `Drop` 不死锁。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::config::Config;
use aigit_upstream::link::Link;
use aigit_upstream::pipe::PipeLink;
use common::{World, write_exec};
use serde_json::json;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

#[test]
fn pipe_fails_fast_with_protocol_and_stderr_on_non_json_and_null_re() {
    let w = World::new("wire-pipe-proto");
    let a = w.machine("alpha");
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );

    // 1. 对端输出 stderr + 非 JSON 行：PipeLink::call 立刻失败（<3s），报 Protocol 且带 stderr。
    let fake_nonjson = w.root.join("fake-ssh-nonjson");
    write_exec(
        &fake_nonjson,
        "#!/bin/sh\necho 'SSH_BANNER_ERR: permission denied' >&2\necho 'NOT_JSON_LINE'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &[
            "config",
            "aigit-upstream.ssh",
            fake_nonjson.to_str().unwrap(),
        ],
    );
    let git = Git::discover(&a.repo, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect(&git, &cfg).unwrap();
    link.timeout = Duration::from_secs(10);
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "非 JSON 行不得干等超时：{:?}",
        t0.elapsed()
    );
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(
        err_obj.code, "protocol",
        "非 JSON 行应报 protocol，实际：{err_obj:?}"
    );
    assert!(
        err_obj.message.contains("SSH_BANNER_ERR"),
        "协议错应带上捕获到的 stderr：{}",
        err_obj.message
    );
    drop(link);

    // 2. 对端返回 re: null 的错误帧：同样立刻报 Protocol，不等超时。
    let fake_null_re = w.root.join("fake-ssh-nullre");
    write_exec(
        &fake_null_re,
        "#!/bin/sh\nread -r _line\necho 'ERR_DETAIL: bad frame' >&2\necho '{\"ok\":false,\"error\":\"usage\",\"message\":\"bad\",\"re\":null}'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &[
            "config",
            "aigit-upstream.ssh",
            fake_null_re.to_str().unwrap(),
        ],
    );
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect(&git, &cfg).unwrap();
    link.timeout = Duration::from_secs(10);
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "re: null 不得干等超时：{:?}",
        t0.elapsed()
    );
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(
        err_obj.code, "protocol",
        "re: null 应报 protocol，实际：{err_obj:?}"
    );
}

#[test]
fn pipe_drop_survives_stdout_flood_without_deadlock() {
    let w = World::new("wire-pipe-flood");
    let a = w.machine("alpha");
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    let flood = w.root.join("fake-ssh-flood");
    write_exec(
        &flood,
        "#!/bin/sh\necho 'FLOOD_ERR' >&2\nprintf 'NOT_JSON\\n'\ndd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\\0' 'X'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", flood.to_str().unwrap()],
    );
    let git = Git::discover(&a.repo, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect_with_timeout(&git, &cfg, Duration::from_secs(3)).unwrap();
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(err_obj.code, "protocol", "{err_obj:?}");
    drop(link);
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "stdout flood 下 PipeLink::drop 不得死锁：{:?}",
        t0.elapsed()
    );
}

#[test]
fn pipe_push_and_fetch_respect_link_timeout() {
    let w = World::new("wire-pipe-git-timeout");
    let a = w.machine("alpha");
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    let hang_ssh = w.root.join("fake-ssh-hang");
    write_exec(&hang_ssh, "#!/bin/sh\nsleep 4\nexit 1\n");
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", hang_ssh.to_str().unwrap()],
    );

    let git = Git::discover(&a.repo, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect_with_timeout(&git, &cfg, Duration::from_millis(300)).unwrap();

    let t0 = Instant::now();
    let push_err = link
        .push(&[format!("{}:{}", common::MAIN, common::MAIN)])
        .unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "push 超时后应立刻终止并返错：{:?}",
        t0.elapsed()
    );
    assert!(
        matches!(push_err, aigit_upstream::link::LinkError::Timeout),
        "push 超时应返回 LinkError::Timeout，实际：{push_err:?}"
    );

    let t1 = Instant::now();
    let fetch_err = link
        .fetch(&[format!("{}:refs/aigit/upstream/main", common::MAIN)])
        .unwrap_err();
    assert!(
        t1.elapsed() < Duration::from_secs(2),
        "fetch 超时后应立刻终止并返错：{:?}",
        t1.elapsed()
    );
    assert!(
        matches!(fetch_err, aigit_upstream::link::LinkError::Timeout),
        "fetch 超时应返回 LinkError::Timeout，实际：{fetch_err:?}"
    );
}
