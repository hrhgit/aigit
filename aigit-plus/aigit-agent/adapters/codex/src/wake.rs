//! Waking an idle Codex CLI session through `codex queue`.
//!
//! A live Codex TUI holds an exclusive lock on
//! `$CODEX_HOME/thread-writer-locks/<thread_id>.lock` and removes it on exit.
//! Before queuing a message we probe that lock with `File::try_lock_shared`:
//! only `WouldBlock` confirms a live process is running this thread. Queuing
//! against a dead thread would succeed and linger until a future `codex resume`,
//! when the message may already be stale.

use aigit_host_kit::contract::{HookEvent, WakeCall, WakeOutcome};
use aigit_plugin_kit::{fsutil, platform};
use serde_json::Value;
use std::ffi::OsStr;
use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Command, Stdio};
use std::time::Duration;

// Only a standalone invocation needs its own deadline and process group.
const STANDALONE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_CAPTURE_BYTES: u64 = 4096;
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
pub(super) fn wake(call: &WakeCall) -> WakeOutcome {
    let codex_home = match resolve_codex_home(call.address) {
        Ok(home) => home,
        Err(reason) => return WakeOutcome::Failed(reason),
    };
    if let Err(reason) = check_session_alive(&codex_home, call.session) {
        return WakeOutcome::Failed(reason);
    }
    enqueue(call, &codex_home, false)
}

/// Direct messages target a saved thread. The queue holds the next turn even
/// when the desktop app has no writer lock for this thread at the moment.
pub(super) fn queue(call: &WakeCall) -> WakeOutcome {
    if !aigit_host_kit::launch::is_session_uuid(call.session) {
        return WakeOutcome::Failed("需要 Codex 会话的完整 UUID".into());
    }
    let home = match super::history::resolve_home() {
        Ok(home) => home,
        Err(reason) => return WakeOutcome::Failed(reason),
    };
    enqueue(call, &home, true)
}

fn enqueue(call: &WakeCall, codex_home: &Path, resume: bool) -> WakeOutcome {
    let mut cmd = Command::new("codex");
    cmd.args(build_queue_args(codex_home, call.session, call.text))
        .current_dir(call.dir)
        .env("CODEX_HOME", codex_home);
    if resume {
        cmd.arg("--resume");
    }
    // The v1 caller owns a process group and a five-second deadline covering
    // the entire adapter. Starting a nested group lets queue escape that kill.
    let standalone = std::env::var_os("AIGIT_AGENT_HOST_CALL").is_none();
    run_codex_queue(&mut cmd, standalone.then_some(STANDALONE_TIMEOUT))
}

/// Infer `$CODEX_HOME` from a Codex transcript path such as
/// `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-....jsonl`.
///
/// Walks ancestor directories from innermost to outermost (skipping the file
/// name itself), locates the `sessions` segment, and returns its parent.
fn codex_home_from_transcript(transcript_path: &str) -> Option<PathBuf> {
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

/// Resolve `$CODEX_HOME` solely from the session's recorded `wake_address`
/// (`transcript_path` under `<codex_home>/sessions/...`). Ephemeral sessions
/// (`--ephemeral`) or sessions without a `sessions/` transcript cannot be woken
/// safely and must never fall back to the caller's `CODEX_HOME` or `$HOME/.codex`.
fn resolve_codex_home(address: Option<&str>) -> Result<PathBuf, String> {
    if let Some(addr) = address.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(addr));
    }
    Err("这个 Codex 会话没有持久化的 sessions 目录（如 --ephemeral），叫不醒".into())
}

/// Verify that a live Codex process holds an exclusive writer lock on
/// `$CODEX_HOME/thread-writer-locks/<session>.lock`.
fn check_session_alive(codex_home: &Path, session: &str) -> Result<(), String> {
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
fn app_server_socket_exists(codex_home: &Path) -> bool {
    let sock = super::app_server::control_socket(codex_home);
    platform::local_socket_connectable(&sock, Duration::from_millis(200))
}

/// Build the argument vector for `codex queue`.
fn build_queue_args(codex_home: &Path, session: &str, text: &str) -> Vec<String> {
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
fn format_stderr_excerpt(raw: &[u8]) -> String {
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

fn spawn_error(error: io::Error) -> WakeOutcome {
    if error.kind() == io::ErrorKind::NotFound {
        WakeOutcome::Failed("找不到 codex 命令（不在 PATH 上）".into())
    } else {
        WakeOutcome::Failed(format!("没能运行 codex：{error}"))
    }
}

fn drain_stderr(mut pipe: ChildStderr) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        let _ = pipe
            .by_ref()
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut captured);
        let _ = io::copy(&mut pipe, &mut io::sink());
        captured
    })
}

fn run_codex_queue(cmd: &mut Command, standalone_timeout: Option<Duration>) -> WakeOutcome {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (status, diagnostics) = if let Some(timeout) = standalone_timeout {
        let mut child = match platform::ProcessGroupChild::spawn(cmd) {
            Ok(child) => child,
            Err(error) => return spawn_error(error),
        };
        let diagnostics = drain_stderr(child.take_stderr().expect("piped stderr"));
        // A descendant can hold stderr open even after queue itself has exited.
        let status = fsutil::wait_backoff(timeout, FIRST_POLL, MAX_POLL, || {
            child
                .try_wait()
                .map(|exit| exit.filter(|_| diagnostics.is_finished()))
        });
        if !matches!(status, Ok(Some(_))) {
            let _ = child.kill_tree();
        }
        match status {
            Ok(Some(exit)) => (Ok(exit), diagnostics),
            Ok(None) => {
                return WakeOutcome::Unconfirmed(format!(
                    "codex queue 超时（超过 {} 秒）",
                    timeout.as_secs()
                ));
            }
            Err(error) => (Err(error), diagnostics),
        }
    } else {
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => return spawn_error(error),
        };
        let diagnostics = drain_stderr(child.stderr.take().expect("piped stderr"));
        (child.wait(), diagnostics)
    };
    let status = match status {
        Ok(exit) => exit,
        Err(error) => {
            return WakeOutcome::Unconfirmed(format!("等待 codex queue 结束失败：{error}"));
        }
    };
    let stderr = diagnostics.join().unwrap_or_default();
    if status.success() {
        return WakeOutcome::Delivered;
    }
    // A signal or lost exit status is not a rejection. The queue may already
    // have accepted the text, so leave it for the next ordinary hook.
    let Some(code) = status.code() else {
        return WakeOutcome::Unconfirmed(format!("codex queue 异常退出（{status}）"));
    };
    let excerpt = format_stderr_excerpt(&stderr);
    if excerpt.is_empty() {
        WakeOutcome::Failed(format!("codex queue 失败（退出码 {code}）"))
    } else {
        WakeOutcome::Failed(format!("codex queue 失败：{excerpt}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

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
        use crate::Codex;
        use aigit_host_kit::contract::Host;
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
    fn resolve_codex_home_requires_recorded_address_and_refuses_ephemeral() {
        let addr = resolve_codex_home(Some("/from/address")).unwrap();
        assert_eq!(addr, PathBuf::from("/from/address"));

        let err_blank = resolve_codex_home(Some("   ")).unwrap_err();
        assert!(err_blank.contains("叫不醒"), "{err_blank}");

        let err_none = resolve_codex_home(None).unwrap_err();
        assert!(err_none.contains("叫不醒"), "{err_none}");
    }

    #[test]
    fn check_session_alive_distinguishes_missing_unlocked_and_exclusively_locked() {
        let tmp = tempfile::tempdir().unwrap();
        let locks_dir = tmp.path().join("thread-writer-locks");
        fs::create_dir_all(&locks_dir).unwrap();

        // 1. Missing lock file -> not alive.
        let err = check_session_alive(tmp.path(), "thr-1").unwrap_err();
        assert!(err.contains("找不到锁文件"), "{err}");

        // 2. Existing but unlocked file -> not alive (and lock is released).
        let lock_path = locks_dir.join("thr-1.lock");
        fs::write(&lock_path, "").unwrap();
        let err = check_session_alive(tmp.path(), "thr-1").unwrap_err();
        assert!(err.contains("未被占用"), "{err}");

        // 3. Exclusively locked by a live holder -> alive.
        let holder = File::options().write(true).open(&lock_path).unwrap();
        holder.lock().unwrap();
        assert_eq!(check_session_alive(tmp.path(), "thr-1"), Ok(()));

        // 4. After holder releases/drops the lock -> no longer alive.
        holder.unlock().unwrap();
        drop(holder);
        assert!(check_session_alive(tmp.path(), "thr-1").is_err());

        // 5. Invalid session ids are rejected.
        assert!(check_session_alive(tmp.path(), "").is_err());
        assert!(check_session_alive(tmp.path(), "../escape").is_err());
    }

    #[test]
    fn build_queue_args_adds_remote_only_when_control_socket_is_live() {
        let tmp = tempfile::tempdir_in(aigit_plugin_kit::testing::socket_temp_root()).unwrap();
        assert_eq!(
            build_queue_args(tmp.path(), "thr-42", "hello"),
            vec!["queue", "--thread", "thr-42", "--message", "hello"]
        );

        let sock_dir = tmp.path().join("app-server-control");
        fs::create_dir_all(&sock_dir).unwrap();
        let sock_path = sock_dir.join("app-server-control.sock");
        // Stale regular file must NOT add `--remote unix://`.
        fs::write(&sock_path, "").unwrap();
        assert_eq!(
            build_queue_args(tmp.path(), "thr-42", "hello"),
            vec!["queue", "--thread", "thr-42", "--message", "hello"]
        );
        let _ = fs::remove_file(&sock_path);

        if let Some(_guard) = platform::bind_test_local_socket(&sock_path) {
            assert_eq!(
                build_queue_args(tmp.path(), "thr-42", "hello"),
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
        let tmp = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("definitely-no-such-codex-binary-xyz");
        cmd.current_dir(tmp.path());
        for timeout in [None, Some(Duration::from_secs(1))] {
            let outcome = run_codex_queue(&mut cmd, timeout);
            assert!(
                matches!(outcome, WakeOutcome::Failed(ref why) if why.contains("找不到 codex")),
                "{outcome:?}"
            );
        }

        let (prog, args) = platform::sleep_command(5);
        let outcome = run_codex_queue(
            Command::new(prog).args(args),
            Some(Duration::from_millis(150)),
        );
        assert!(
            matches!(outcome, WakeOutcome::Unconfirmed(ref why) if why.contains("超时")),
            "{outcome:?}"
        );
    }

    #[test]
    fn queue_distinguishes_acceptance_refusal_and_abnormal_termination() {
        for timeout in [None, Some(Duration::from_secs(2))] {
            let run = |script| run_codex_queue(&mut platform::shell_command(script, &[]), timeout);
            assert_eq!(run("exit 0"), WakeOutcome::Delivered);
            assert_eq!(
                run("exit 2"),
                WakeOutcome::Failed("codex queue 失败（退出码 2）".into())
            );
            assert_eq!(
                run("echo rejected >&2\nexit 1"),
                WakeOutcome::Failed("codex queue 失败：rejected".into())
            );
            #[cfg(unix)]
            assert!(matches!(run("kill -TERM $$"), WakeOutcome::Unconfirmed(_)));
        }
    }

    #[test]
    fn run_codex_queue_timeout_kills_descendant_process_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let Some((prog, args)) = platform::grandchild_sleep_command(&pid_file, 30) else {
            return;
        };
        let outcome = run_codex_queue(
            Command::new(prog).args(args),
            Some(Duration::from_millis(250)),
        );
        assert!(
            matches!(outcome, WakeOutcome::Unconfirmed(ref why) if why.contains("超时")),
            "{outcome:?}"
        );

        let pid_text = fs::read_to_string(&pid_file).expect("grandchild pid recorded");
        let pid: u32 = pid_text.trim().parse().expect("numeric pid");
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform::is_process_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let alive = platform::is_process_alive(pid);
        if alive {
            let _ = platform::kill_pid(pid);
        }
        assert!(
            !alive,
            "grandchild pid {pid} must be terminated when codex queue times out"
        );
    }
}
