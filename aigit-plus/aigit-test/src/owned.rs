//! One command owns one process group and one temporary directory.
//! Checkout files, shared build caches and unrelated processes are never swept.

use crate::{Error, Result, platform};
use aigit_plugin_kit::platform::ProcessGroupChild;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};
use tempfile::{Builder, TempDir};

pub(crate) enum End {
    Exited(ExitStatus),
    Timeout,
    Interrupted(i32),
}

pub(crate) fn run(
    mut cmd: Command,
    state_dir: Option<&Path>,
    timeout: Option<Duration>,
    mut record: impl FnMut(Option<u32>) -> Result<()>,
) -> Result<End> {
    let interrupts = platform::Interrupts::install()?;
    let scratch = scratch_dir(state_dir)?;
    for name in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(name, scratch.path());
    }
    // A worker's scratch space lives under the outer repository's git dir.
    // Git must still find repositories created by tests, but stop above them.
    if let Some(dir) = state_dir {
        let boundary = aigit_plugin_kit::git::normalize_repo_path(dir.to_path_buf());
        let inherited = std::env::var_os("GIT_CEILING_DIRECTORIES");
        let ceilings =
            std::iter::once(boundary).chain(inherited.iter().flat_map(std::env::split_paths));
        let paths = std::env::join_paths(ceilings)
            .map_err(|e| Error::new("exec", format!("无法设置测试目录的 Git 查找边界：{e}")))?;
        cmd.env("GIT_CEILING_DIRECTORIES", paths);
    }
    let mut child = platform::spawn(&mut cmd)
        .map_err(|e| Error::new("exec", format!("无法启动测试命令：{e}")))?;
    drop(cmd);
    let result = record(Some(child.id()))
        .and_then(|()| wait(&mut child, timeout, &interrupts).map_err(Into::into));

    // The exit status is the command's. Reclaim its remaining children before
    // forgetting the group or removing any of their temporary files.
    child.finish(platform::TERM_GRACE)?;
    scratch.close()?;
    record(None)?;
    match interrupts.received() {
        Some(signal) => Ok(End::Interrupted(signal)),
        None => result,
    }
}

fn wait(
    child: &mut ProcessGroupChild,
    timeout: Option<Duration>,
    interrupts: &platform::Interrupts,
) -> io::Result<End> {
    let started = Instant::now();
    let mut poll = Duration::from_millis(2);
    loop {
        if let Some(signal) = interrupts.received() {
            return Ok(End::Interrupted(signal));
        }
        if let Some(status) = child.try_wait()? {
            return Ok(End::Exited(status));
        }
        let sleep = match timeout {
            Some(limit) => match limit.checked_sub(started.elapsed()) {
                Some(left) => poll.min(left),
                None => return Ok(End::Timeout),
            },
            None => poll,
        };
        std::thread::sleep(sleep);
        poll = (poll * 2).min(Duration::from_millis(50));
    }
}

// The worker lock and running record already identify a single owner. Local
// commands can run concurrently, so each gets a fresh random system temp dir.
fn scratch_dir(state_dir: Option<&Path>) -> io::Result<TempDir> {
    match state_dir {
        Some(dir) => Builder::new()
            .prefix(&scratch_name(std::process::id()))
            .rand_bytes(0)
            .tempdir_in(dir),
        None => Builder::new().prefix("ait-").tempdir(),
    }
}

fn scratch_name(pid: u32) -> String {
    format!("run-{pid}.tmp")
}

pub(crate) fn recover(dir: &Path, pid: u32) -> io::Result<()> {
    match std::fs::remove_dir_all(dir.join(scratch_name(pid))) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Run an uncommitted working-tree test without publishing a trunk result.
/// Its stdout/stderr and exit code stay with the caller.
pub fn exec(dir: &Path, argv: &[OsString], json: bool) -> Result<i32> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| Error::new("usage", "缺少测试命令"))?;
    let mut cmd = Command::new(program);
    cmd.args(args);
    let mut cmd = platform::prepare(cmd)?;
    cmd.current_dir(dir);
    aigit_plugin_kit::testing::isolate_test_env(&mut cmd);
    if json {
        cmd.stdout(std::io::stderr());
    }
    let code = match run(cmd, None, None, |_| Ok(()))? {
        End::Exited(status) => platform::exit_code(status),
        End::Interrupted(signal) => 128 + signal,
        End::Timeout => unreachable!("local commands have no deadline"),
    };
    if json {
        aigit_plugin_kit::out::line(
            serde_json::json!({"ok": true, "passed": code == 0, "exit_code": code}),
        );
    }
    Ok(code)
}
