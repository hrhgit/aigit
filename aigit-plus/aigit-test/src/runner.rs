//! Execute a single test command in the persistent test directory with timeout,
//! process-tree termination, `AIGIT_TEST_JOBS`, and bounded tail capture.

use crate::junit::TestCase;
use crate::{Error, Result, platform};
use aigit_plugin_kit::git::LOCATION_VARS;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Keep at most this many lines from the tail of test command output.
const TAIL_LINES: usize = 40;
/// Read at most this many bytes from the end of the output file (64 KiB).
const TAIL_READ_BYTES: u64 = 64 * 1024;
/// Cap stored output tail at this many UTF-8 characters.
const TAIL_MAX_CHARS: usize = 4000;

const FIRST_POLL: Duration = Duration::from_millis(2);
const MAX_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub passed: bool,
    pub timed_out: bool,
    pub output_tail: String,
    /// Parsed JUnit XML test cases when report globs were configured and parsed cleanly.
    pub test_cases: Option<Vec<TestCase>>,
    /// Reason why JUnit XML report loading/parsing failed (falls back to exit-code-only).
    pub report_error: Option<String>,
}

/// Per-invocation environment and timeout settings for `execute_command`.
pub struct RunEnv<'a> {
    pub commit: &'a str,
    pub block_name: &'a str,
    pub jobs: usize,
    pub timeout_secs: u64,
    /// Set `AIGIT_TEST_CLEAN=1` during periodic clean rebuilds.
    pub clean: bool,
}

/// Run `cmd` (a test command: `sh -c <script>`, perhaps under
/// `aigit-readfs`) in `test_dir` with `AIGIT_TEST_JOBS` set and a hard
/// timeout. Kills the entire child process group on timeout and reports the
/// active child PGID via `on_pgid` for crash recovery.
pub fn execute_command(
    mut cmd: Command,
    test_dir: &Path,
    state_dir: &Path,
    env: &RunEnv<'_>,
    mut on_pgid: impl FnMut(Option<u32>),
) -> Result<RunOutcome> {
    fs::create_dir_all(state_dir)?;
    let out_path = state_dir.join(format!("run-{}.out", std::process::id()));
    let out_file = File::create(&out_path)?;
    let err_file = out_file.try_clone()?;

    cmd.current_dir(test_dir)
        .stdin(Stdio::null())
        .stdout(out_file)
        .stderr(err_file)
        .env("AIGIT_TEST_JOBS", env.jobs.to_string())
        .env("AIGIT_TEST_COMMIT", env.commit)
        .env("AIGIT_TEST_BLOCK", env.block_name);
    if env.clean {
        cmd.env("AIGIT_TEST_CLEAN", "1");
    } else {
        cmd.env_remove("AIGIT_TEST_CLEAN");
    }

    // Clear repository/hook overrides so test commands interact cleanly with `test_dir`.
    for var in LOCATION_VARS
        .iter()
        .chain(&["AIGIT_HOOK", "AIGIT_NESTED", "AIGIT_DIR", "AIGIT_EXE"])
    {
        cmd.env_remove(var);
    }

    platform::own_group(&mut cmd);
    let spawned = cmd.spawn();
    drop(cmd);

    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&out_path);
            return Err(Error::new("exec", format!("无法启动测试命令：{e}")));
        }
    };
    on_pgid(Some(child.id()));

    let deadline = Instant::now() + Duration::from_secs(env.timeout_secs);
    let mut poll = FIRST_POLL;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                platform::kill_tree(&mut child);
                break None;
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(poll.min(remaining));
                poll = (poll * 2).min(MAX_POLL);
            }
            Err(e) => {
                platform::kill_tree(&mut child);
                on_pgid(None);
                let _ = fs::remove_file(&out_path);
                return Err(e.into());
            }
        }
    };
    on_pgid(None);

    let tail = read_tail(&out_path);
    let _ = fs::remove_file(&out_path);
    let Some(status) = status else {
        let note = format!("测试命令超时（超过 {} 秒），已终止子进程", env.timeout_secs);
        let output_tail = if tail.is_empty() {
            note
        } else {
            format!("{tail}\n[{note}]")
        };
        return Ok(RunOutcome {
            passed: false,
            timed_out: true,
            output_tail,
            test_cases: None,
            report_error: None,
        });
    };
    Ok(RunOutcome {
        passed: status.success(),
        timed_out: false,
        output_tail: tail,
        test_cases: None,
        report_error: None,
    })
}

fn read_tail(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > TAIL_READ_BYTES {
        let _ = file.seek(SeekFrom::Start(len - TAIL_READ_BYTES));
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    let joined = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let skip = joined.chars().count().saturating_sub(TAIL_MAX_CHARS);
    joined
        .chars()
        .skip(skip)
        .collect::<String>()
        .trim_end()
        .to_string()
}
