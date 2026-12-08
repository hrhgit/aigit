//! Waking an idle Codex CLI session through `codex queue`.
//!
//! A live Codex TUI holds an exclusive lock on
//! `$CODEX_HOME/thread-writer-locks/<thread_id>.lock` and removes it on exit.
//! Before queuing a message we probe that lock with `File::try_lock_shared`:
//! only `WouldBlock` confirms a live process is running this thread. Queuing
//! against a dead thread would succeed and linger until a future `codex resume`,
//! when the message may already be stale.

use crate::contract::{HookEvent, WakeCall};
use crate::platform;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const QUEUE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CAPTURE_BYTES: usize = 4096;
const MAX_ERR_BYTES: usize = 300;
const FIRST_POLL: Duration = Duration::from_millis(10);
const MAX_POLL: Duration = Duration::from_millis(50);

/// Extract `$CODEX_HOME` from the main agent's `transcript_path` hook field.
pub(super) fn wake_address(event: &HookEvent) -> Option<String> {
    let raw = event.raw.get("transcript_path").and_then(Value::as_str)?;
    let home = codex_home_from_transcript(raw)?;
    home.into_os_string().into_string().ok()
}

/// Queue `call.text` into an alive Codex session via `codex queue`.
pub(super) fn wake(call: &WakeCall) -> Result<(), String> {
    let env_home = std::env::var_os("CODEX_HOME");
    let codex_home = resolve_codex_home(call.address, env_home.as_deref(), platform::home_dir())?;
    check_session_alive(&codex_home, call.session)?;
    let args = build_queue_args(&codex_home, call.session, call.text);
    run_codex_queue(
        OsStr::new("codex"),
        &codex_home,
        call.dir,
        &args,
        QUEUE_TIMEOUT,
    )
}

/// Infer `$CODEX_HOME` from a Codex transcript path such as
/// `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-....jsonl`.
///
/// Walks ancestor directories from innermost to outermost (skipping the file
/// name itself), locates the `sessions` segment, and returns its parent.
pub(crate) fn codex_home_from_transcript(transcript_path: &str) -> Option<PathBuf> {
    let trimmed = transcript_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut cur = Path::new(trimmed).parent();
    while let Some(dir) = cur {
        if dir.file_name().and_then(OsStr::to_str) == Some("sessions") {
            let home = dir.parent()?;
            return (!home.as_os_str().is_empty()).then(|| home.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// Pick `$CODEX_HOME`: recorded `wake_address`, then `CODEX_HOME` env, then
/// `$HOME/.codex`.
pub(crate) fn resolve_codex_home(
    address: Option<&str>,
    env_codex_home: Option<&OsStr>,
    home_dir: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(addr) = address.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(addr));
    }
    if let Some(env) = env_codex_home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(env));
    }
    if let Some(home) = home_dir {
        return Ok(home.join(".codex"));
    }
    Err("找不到 CODEX_HOME，没法检查 Codex 会话状态".into())
}

/// Verify that a live Codex process holds an exclusive writer lock on
/// `$CODEX_HOME/thread-writer-locks/<session>.lock`.
pub(crate) fn check_session_alive(codex_home: &Path, session: &str) -> Result<(), String> {
    if session.is_empty() {
        return Err("缺少会话号".into());
    }
    if session.contains(['/', '\\']) || matches!(session, "." | "..") {
        return Err(format!("会话号格式不对：{session}"));
    }
    let lock_path = codex_home
        .join("thread-writer-locks")
        .join(format!("{session}.lock"));
    let file = match File::open(&lock_path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("Codex 会话 {session} 没在跑（找不到锁文件）"));
        }
        Err(e) => {
            return Err(format!(
                "打不开 Codex 会话锁文件 {}：{e}",
                lock_path.display()
            ));
        }
    };
    match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => Ok(()),
        Ok(()) => {
            let _ = file.unlock();
            Err(format!("Codex 会话 {session} 没在跑（锁文件未被占用）"))
        }
        Err(TryLockError::Error(e)) => Err(format!("检查 Codex 会话锁失败：{e}")),
    }
}

/// Whether the user's app-server daemon control socket under `$CODEX_HOME` is
/// actually accepting connections (rejecting stale socket files left by a crash).
pub(crate) fn app_server_socket_exists(codex_home: &Path) -> bool {
    let sock = codex_home
        .join("app-server-control")
        .join("app-server-control.sock");
    platform::local_socket_connectable(&sock, Duration::from_millis(200))
}

/// Build the argument vector for `codex queue`.
pub(crate) fn build_queue_args(codex_home: &Path, session: &str, text: &str) -> Vec<String> {
    let mut args = vec![
        "queue".into(),
        "--thread".into(),
        session.into(),
        "--message".into(),
        text.into(),
    ];
    if app_server_socket_exists(codex_home) {
        args.push("--remote".into());
        args.push("unix://".into());
    }
    args
}

/// Keep the first one or two non-empty lines of stderr, truncated to at most
/// `MAX_ERR_BYTES` on a valid UTF-8 boundary.
pub(crate) fn format_stderr_excerpt(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut excerpt = String::new();
    if let Some(first) = lines.next() {
        excerpt.push_str(first);
        if let Some(second) = lines.next() {
            excerpt.push_str(" | ");
            excerpt.push_str(second);
        }
    }
    if excerpt.len() > MAX_ERR_BYTES {
        let mut end = MAX_ERR_BYTES;
        while !excerpt.is_char_boundary(end) {
            end -= 1;
        }
        excerpt.truncate(end);
        excerpt.push('…');
    }
    excerpt
}

fn run_codex_queue(
    program: &OsStr,
    codex_home: &Path,
    dir: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<(), String> {
    let mut child = match Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err("找不到 codex 命令（不在 PATH 上）".into());
        }
        Err(e) => return Err(format!("没能运行 codex：{e}")),
    };

    // Drain stderr on a helper thread so a noisy failure never blocks on pipe capacity.
    let stderr_thread = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 1024];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let keep = MAX_CAPTURE_BYTES.saturating_sub(captured.len());
                if keep > 0 {
                    captured.extend_from_slice(&buf[..n.min(keep)]);
                }
            }
            captured
        })
    });

    let deadline = Instant::now() + timeout;
    let mut poll = FIRST_POLL;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(poll.min(remaining));
                poll = (poll * 2).min(MAX_POLL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 codex queue 结束失败：{e}"));
            }
        }
    };

    let Some(status) = status else {
        // Do not block joining stderr_thread after killing on timeout in case
        // a descendant process inherited the pipe.
        return Err(format!("codex queue 超时（超过 {} 秒）", timeout.as_secs()));
    };

    if status.success() {
        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }
        return Ok(());
    }

    let raw_stderr = stderr_thread
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let excerpt = format_stderr_excerpt(&raw_stderr);
    if !excerpt.is_empty() {
        Err(format!("codex queue 失败：{excerpt}"))
    } else if let Some(code) = status.code() {
        Err(format!("codex queue 失败（退出码 {code}）"))
    } else {
        Err("codex queue 异常退出".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "aigit-agent-codex-wake-unit-{label}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn codex_home_from_transcript_parses_standard_nested_and_invalid_paths() {
        assert_eq!(
            codex_home_from_transcript(
                "/home/alice/.codex/sessions/2026/12/07/rollout-2026-12-07T10-00-00-abc.jsonl"
            ),
            Some(PathBuf::from("/home/alice/.codex"))
        );
        // Nested `sessions` earlier in the path: picks the innermost one before the file.
        assert_eq!(
            codex_home_from_transcript(
                "/tmp/sessions/work/custom-codex/sessions/2026/01/02/rollout.jsonl"
            ),
            Some(PathBuf::from("/tmp/sessions/work/custom-codex"))
        );
        // Directly under sessions/.
        assert_eq!(
            codex_home_from_transcript("/var/codex/sessions/rollout.jsonl"),
            Some(PathBuf::from("/var/codex"))
        );
        // Missing `sessions`, bare `sessions/...` with empty parent, or filename named `sessions`.
        assert_eq!(codex_home_from_transcript("/tmp/rollout.jsonl"), None);
        assert_eq!(
            codex_home_from_transcript("sessions/2026/rollout.jsonl"),
            None
        );
        assert_eq!(codex_home_from_transcript("/home/alice/sessions"), None);
        assert_eq!(
            codex_home_from_transcript("/home/alice/.codex/archived_sessions/2026/r.jsonl"),
            None
        );
        assert_eq!(codex_home_from_transcript(""), None);
        assert_eq!(codex_home_from_transcript("   "), None);
    }

    #[test]
    fn host_can_wake_and_extracts_wake_address() {
        use crate::contract::Host;
        use crate::hosts::codex::Codex;
        use serde_json::json;

        assert!(Codex.can_wake());

        let with_transcript = Codex
            .parse(
                Some("SessionStart"),
                &json!({
                    "hook_event_name": "SessionStart",
                    "session_id": "thr-1",
                    "cwd": "/work/demo",
                    "transcript_path": "/custom/codex-home/sessions/2026/12/07/rollout-thr-1.jsonl"
                }),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            Codex.wake_address(&with_transcript).as_deref(),
            Some("/custom/codex-home")
        );

        let without_sessions = Codex
            .parse(
                Some("Stop"),
                &json!({
                    "hook_event_name": "Stop",
                    "session_id": "thr-1",
                    "cwd": "/work/demo",
                    "transcript_path": "/tmp/rollout.jsonl"
                }),
            )
            .unwrap()
            .unwrap();
        assert_eq!(Codex.wake_address(&without_sessions), None);
    }

    #[test]
    fn resolve_codex_home_prefers_address_then_env_then_home() {
        let addr = resolve_codex_home(
            Some("/from/address"),
            Some(OsStr::new("/from/env")),
            Some(PathBuf::from("/from/home")),
        )
        .unwrap();
        assert_eq!(addr, PathBuf::from("/from/address"));

        let from_env = resolve_codex_home(
            Some("   "),
            Some(OsStr::new("/from/env")),
            Some(PathBuf::from("/from/home")),
        )
        .unwrap();
        assert_eq!(from_env, PathBuf::from("/from/env"));

        let from_home = resolve_codex_home(
            None,
            Some(OsStr::new("")),
            Some(PathBuf::from("/from/home")),
        )
        .unwrap();
        assert_eq!(from_home, PathBuf::from("/from/home/.codex"));

        assert!(resolve_codex_home(None, None, None).is_err());
    }

    #[test]
    fn check_session_alive_distinguishes_missing_unlocked_and_exclusively_locked() {
        let tmp = TempDir::new("lock");
        let locks_dir = tmp.0.join("thread-writer-locks");
        fs::create_dir_all(&locks_dir).unwrap();

        // 1. Missing lock file -> not alive.
        let err = check_session_alive(&tmp.0, "thr-1").unwrap_err();
        assert!(err.contains("找不到锁文件"), "{err}");

        // 2. Existing but unlocked file -> not alive (and lock is released).
        let lock_path = locks_dir.join("thr-1.lock");
        fs::write(&lock_path, "").unwrap();
        let err = check_session_alive(&tmp.0, "thr-1").unwrap_err();
        assert!(err.contains("未被占用"), "{err}");

        // 3. Exclusively locked by a live holder -> alive.
        let holder = File::options().write(true).open(&lock_path).unwrap();
        holder.lock().unwrap();
        assert_eq!(check_session_alive(&tmp.0, "thr-1"), Ok(()));

        // 4. After holder releases/drops the lock -> no longer alive.
        holder.unlock().unwrap();
        drop(holder);
        assert!(check_session_alive(&tmp.0, "thr-1").is_err());

        // 5. Invalid session ids are rejected.
        assert!(check_session_alive(&tmp.0, "").is_err());
        assert!(check_session_alive(&tmp.0, "../escape").is_err());
    }

    #[test]
    fn build_queue_args_adds_remote_only_when_control_socket_is_live() {
        let tmp = TempDir::new("args");
        assert_eq!(
            build_queue_args(&tmp.0, "thr-42", "hello"),
            vec!["queue", "--thread", "thr-42", "--message", "hello"]
        );

        let sock_dir = tmp.0.join("app-server-control");
        fs::create_dir_all(&sock_dir).unwrap();
        let sock_path = sock_dir.join("app-server-control.sock");
        // Stale regular file must NOT add `--remote unix://`.
        fs::write(&sock_path, "").unwrap();
        assert_eq!(
            build_queue_args(&tmp.0, "thr-42", "hello"),
            vec!["queue", "--thread", "thr-42", "--message", "hello"]
        );
        let _ = fs::remove_file(&sock_path);

        if let Some(_guard) = platform::bind_test_local_socket(&sock_path) {
            assert_eq!(
                build_queue_args(&tmp.0, "thr-42", "hello"),
                vec![
                    "queue",
                    "--thread",
                    "thr-42",
                    "--message",
                    "hello",
                    "--remote",
                    "unix://",
                ]
            );
        }
    }

    #[test]
    fn format_stderr_excerpt_takes_first_two_lines_and_truncates_safely() {
        assert_eq!(format_stderr_excerpt(b"\n  \n"), "");
        assert_eq!(
            format_stderr_excerpt(
                b"\nError: failed to load configuration\n  caused by: bad toml  \nignored third line\n"
            ),
            "Error: failed to load configuration | caused by: bad toml"
        );

        let long = "错".repeat(200);
        let excerpt = format_stderr_excerpt(long.as_bytes());
        assert!(excerpt.ends_with('…'), "{excerpt}");
        assert!(excerpt.len() <= MAX_ERR_BYTES + "…".len());
    }

    #[test]
    fn run_codex_queue_reports_missing_binary_and_timeout() {
        let tmp = TempDir::new("run");
        let missing = run_codex_queue(
            OsStr::new("definitely-no-such-codex-binary-xyz"),
            &tmp.0,
            &tmp.0,
            &[],
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(missing.contains("找不到 codex"), "{missing}");

        // Cross-platform timeout test via platform::sleep_command.
        let (prog, args) = platform::sleep_command(5);
        let err =
            run_codex_queue(&prog, &tmp.0, &tmp.0, &args, Duration::from_millis(150)).unwrap_err();
        assert!(err.contains("超时"), "{err}");
    }
}
