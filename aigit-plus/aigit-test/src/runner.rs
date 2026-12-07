//! Execute a single test command in the persistent test directory with timeout,
//! process-tree termination, `AIGIT_TEST_JOBS`, and bounded tail capture.

use crate::{Result, TestError, platform};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Stdio;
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
}

/// Run `script` via `sh -c` in `test_dir` with `AIGIT_TEST_JOBS` set and
/// a hard `timeout_secs` limit. Kills the entire child process group on timeout.
pub fn execute_command(
    script: &str,
    test_dir: &Path,
    state_dir: &Path,
    commit: &str,
    block_name: &str,
    jobs: usize,
    timeout_secs: u64,
) -> Result<RunOutcome> {
    fs::create_dir_all(state_dir)?;
    let out_path = state_dir.join(format!("run-{}.out", std::process::id()));
    let out_file = File::create(&out_path)?;
    let err_file = out_file.try_clone()?;

    let mut cmd = platform::shell_command(script);
    cmd.current_dir(test_dir)
        .stdin(Stdio::null())
        .stdout(out_file)
        .stderr(err_file)
        .env("AIGIT_TEST_JOBS", jobs.to_string())
        .env("AIGIT_TEST_COMMIT", commit)
        .env("AIGIT_TEST_BLOCK", block_name);

    // Clear repository/hook overrides so test commands interact cleanly with `test_dir`.
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "AIGIT_HOOK",
        "AIGIT_NESTED",
    ] {
        cmd.env_remove(var);
    }

    platform::own_group(&mut cmd);
    let spawned = cmd.spawn();
    drop(cmd);

    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&out_path);
            return Err(TestError::new("exec", format!("无法启动测试命令：{e}")));
        }
    };

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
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
                let _ = fs::remove_file(&out_path);
                return Err(e.into());
            }
        }
    };

    let tail = read_tail(&out_path);
    let _ = fs::remove_file(&out_path);

    match status {
        None => {
            let note = format!("测试命令超时（超过 {timeout_secs} 秒），已终止子进程");
            let output_tail = if tail.is_empty() {
                note
            } else {
                format!("{tail}\n[{note}]")
            };
            Ok(RunOutcome {
                passed: false,
                timed_out: true,
                output_tail,
            })
        }
        Some(st) => Ok(RunOutcome {
            passed: st.success(),
            timed_out: false,
            output_tail: tail,
        }),
    }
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
    let start = lines.len().saturating_sub(TAIL_LINES);
    let joined = lines[start..].join("\n");
    let chars: Vec<char> = joined.chars().collect();
    let trimmed: String = chars[chars.len().saturating_sub(TAIL_MAX_CHARS)..]
        .iter()
        .collect();
    trimmed.trim_end().to_string()
}
