//! One request per process, including the full lifetime of all three pipes.

use crate::platform::ProcessGroupChild;
use aigit_host_kit::frame::{MAX_FRAME, decode, encode};
use aigit_plugin_kit::{aigit, fsutil};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

const PARENT: &str = "AIGIT_AGENT_HOST_CALL";
/// Calls made while an agent or a page is waiting.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Setup runs the host's own installer: Claude Code for Windows needs about
/// seven seconds to add or remove its plugin.
pub(super) const SETUP_TIMEOUT: Duration = Duration::from_secs(60);
const DIAGNOSTIC_BYTES: u64 = 4096;

struct Response {
    status: ExitStatus,
    reply: Result<String, String>,
    stderr: Vec<u8>,
}

pub(super) fn check_nested(op: &str) -> Result<(), String> {
    if let Some(parent) = std::env::var_os(PARENT) {
        return Err(format!(
            "宿主递归调用：{} → aigit-agent host {op}，请移除同层调用",
            parent.to_string_lossy()
        ));
    }
    Ok(())
}

/// Error returned by [`invoke`], preserving whether the adapter
/// process was started and any valid JSON error object emitted before exit.
#[derive(Debug)]
pub struct InvokeError {
    pub started: bool,
    pub message: String,
    pub reply: Option<Value>,
}

/// Invoke the selected absolute program outside directory locks, killing it
/// after `limit`. The caller validates the response according to the
/// operation's protocol. A failure carries `started` and any parsed JSON reply
/// emitted before a non-zero exit so callers can inspect structured fields
/// (such as `written`) without matching human text.
pub fn invoke(
    program: &Path,
    op: &str,
    cwd: &Path,
    input: &Value,
    limit: Duration,
) -> Result<Value, InvokeError> {
    let bytes = encode(input).map_err(|why| InvokeError {
        started: false,
        message: format!("{} {op} {why}", program.display()),
        reply: None,
    })?;
    run_with_reply(program, op, cwd, bytes, false, limit)
}

/// A read-only adapter command with no request frame. Keep the same process
/// group, deadline, response limits and recursion checks as setup and wake.
pub(crate) fn query<T: DeserializeOwned>(
    program: &Path,
    op: &str,
    cwd: &Path,
) -> Result<T, String> {
    query_within(program, op, cwd, TIMEOUT)
}

pub(super) fn query_within<T: DeserializeOwned>(
    program: &Path,
    op: &str,
    cwd: &Path,
    limit: Duration,
) -> Result<T, String> {
    run_with_reply(program, op, cwd, Vec::new(), false, limit).map_err(|e| e.message)
}

pub(super) fn session_index(program: &Path, cwd: &Path) -> Result<Value, String> {
    run_with_reply(program, "sessions", cwd, Vec::new(), true, TIMEOUT).map_err(|e| e.message)
}

/// Until we start writing the request, a wake cannot have delivered its text.
#[derive(Debug)]
pub(super) enum CallError {
    NotSent(String),
    Started(String),
}

impl CallError {
    pub(super) fn message(self) -> String {
        match self {
            Self::NotSent(why) | Self::Started(why) => why,
        }
    }
}

pub(super) fn invoke_typed<T: DeserializeOwned>(
    program: &Path,
    op: &str,
    cwd: &Path,
    input: &impl Serialize,
) -> Result<T, CallError> {
    let bytes = encode(input)
        .map_err(|why| CallError::NotSent(format!("{} {op} {why}", program.display())))?;
    run(program, op, cwd, bytes)
}

fn run<T: DeserializeOwned>(
    program: &Path,
    op: &str,
    cwd: &Path,
    bytes: Vec<u8>,
) -> Result<T, CallError> {
    run_with_reply(program, op, cwd, bytes, false, TIMEOUT).map_err(|e| {
        if e.started {
            CallError::Started(e.message)
        } else {
            CallError::NotSent(e.message)
        }
    })
}

fn run_with_reply<T: DeserializeOwned>(
    program: &Path,
    op: &str,
    cwd: &Path,
    bytes: Vec<u8>,
    index_only: bool,
    limit: Duration,
) -> Result<T, InvokeError> {
    let not_sent = |message: String| InvokeError {
        started: false,
        message,
        reply: None,
    };
    let started = |message: String, reply: Option<Value>| InvokeError {
        started: true,
        message,
        reply,
    };
    check_nested(op).map_err(not_sent)?;
    let call = format!("{} {op}", program.display());
    aigit_host_kit::check_program(program).map_err(not_sent)?;
    let mut cmd = aigit::command_with(cwd, Some(program.as_os_str()));
    if index_only {
        cmd.env("AIGIT_SESSION_INDEX_ONLY", "1");
    }
    cmd.arg(op)
        .env(PARENT, &call)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ProcessGroupChild::spawn(&mut cmd)
        .map_err(|e| not_sent(format!("{call} 启动失败：{e}")))?;
    let out = communicate(&mut child, bytes, limit).map_err(|e| {
        let _ = child.kill_tree();
        started(format!("{call}：{e}"), None)
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reply = out
            .reply
            .ok()
            .and_then(|s| decode::<Value>(s.as_bytes()).ok());
        let message = reply
            .as_ref()
            .and_then(|r| r["message"].as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| stderr.trim());
        return Err(started(
            format!("{call} 退出失败（{}）{message}", out.status),
            reply,
        ));
    }
    out.reply
        .and_then(|s| decode(s.as_bytes()))
        .map_err(|why| started(format!("{call} 的标准输出无效：{why}"), None))
}

fn communicate(
    child: &mut ProcessGroupChild,
    data: Vec<u8>,
    limit: Duration,
) -> io::Result<Response> {
    let mut stdin = child.take_stdin().expect("piped stdin");
    let stdout = child.take_stdout().expect("piped stdout");
    let mut stderr = child.take_stderr().expect("piped stderr");
    let writer = thread::Builder::new().spawn(move || stdin.write_all(&data))?;
    let reader = thread::Builder::new().spawn(move || {
        let mut pipe = stdout;
        let reply = read_frame(&mut pipe);
        // Drain any excess without allocating; the peer may be blocked writing.
        if reply.is_err() {
            let _ = io::copy(&mut pipe, &mut io::sink());
        }
        reply
    })?;
    let diagnostic = thread::Builder::new().spawn(move || {
        let mut excerpt = Vec::new();
        stderr
            .by_ref()
            .take(DIAGNOSTIC_BYTES)
            .read_to_end(&mut excerpt)?;
        io::copy(&mut stderr, &mut io::sink())?;
        Ok::<_, io::Error>(excerpt)
    })?;

    // A descendant may inherit even just stdin. Joining the writer after the
    // direct child exits would then wait forever on a large request.
    let status = fsutil::wait_backoff(
        limit,
        Duration::from_millis(1),
        Duration::from_millis(25),
        || {
            let status = child.try_wait()?;
            Ok::<_, io::Error>(status.filter(|_| {
                writer.is_finished() && reader.is_finished() && diagnostic.is_finished()
            }))
        },
    )?
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "调用超时（{} 秒），请检查宿主程序及其子进程",
                limit.as_secs_f32()
            ),
        )
    })?;
    let written = writer
        .join()
        .map_err(|_| io::Error::other("写入线程异常"))?;
    if status.success() {
        written?;
    }
    let reply = reader
        .join()
        .map_err(|_| io::Error::other("读取输出线程异常"))?;
    let stderr = diagnostic
        .join()
        .map_err(|_| io::Error::other("读取错误线程异常"))??;
    Ok(Response {
        status,
        reply,
        stderr,
    })
}

/// Bound the whole stream, including whitespace after the JSON. A limited
/// deserializer alone would accept valid JSON followed by a truncated suffix.
pub(super) fn read_frame(input: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    input
        .take((MAX_FRAME + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FRAME {
        return Err(format!("消息超过 {MAX_FRAME} 字节"));
    }
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_to_spawn_cannot_have_sent_the_request() {
        let exe = std::env::current_exe().unwrap();
        let missing_dir = exe.join("not-a-directory");
        let request = serde_json::json!({});
        let err = invoke_typed::<Value>(&exe, "wake", &missing_dir, &request).unwrap_err();
        assert!(matches!(err, CallError::NotSent(_)), "{err:?}");
    }

    #[test]
    fn trailing_bytes_cannot_hide_behind_a_valid_maximum_size_frame() {
        let mut message = b"{}".to_vec();
        message.resize(MAX_FRAME, b' ');
        assert!(read_frame(message.as_slice()).is_ok());
        message.push(b'!');
        assert!(read_frame(message.as_slice()).unwrap_err().contains("超过"));
    }
}
