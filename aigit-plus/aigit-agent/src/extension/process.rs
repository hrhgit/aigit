//! One request per process, including the full lifetime of all three pipes.

use crate::platform::ProcessGroupChild;
use aigit_plugin_kit::{aigit, fsutil};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

pub(super) const MAX_FRAME: usize = 4 * 1024 * 1024;
const PARENT: &str = "AIGIT_AGENT_HOST_CALL";
const TIMEOUT: Duration = Duration::from_secs(5);
const DIAGNOSTIC_BYTES: u64 = 4096;

struct Response {
    status: ExitStatus,
    reply: Result<Value, String>,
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

/// Invoke the selected absolute program outside directory locks. The caller
/// validates the response according to the operation's protocol.
pub fn invoke(program: &Path, op: &str, cwd: &Path, input: &Value) -> Result<Value, String> {
    check_nested(op)?;
    let call = format!("{} {op}", program.display());
    let mut cmd = aigit::command_with(cwd, Some(program.as_os_str()));
    cmd.arg(op).env(PARENT, &call);
    let mut bytes = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME {
        return Err(format!("{call} 请求超过 {MAX_FRAME} 字节，请分批执行"));
    }
    super::check_program(program)?;
    let out = exchange(&mut cmd, bytes).map_err(|e| format!("{call}：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = out
            .reply
            .as_ref()
            .ok()
            .and_then(|r| r["message"].as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| stderr.trim());
        return Err(format!("{call} 退出失败（{}）{message}", out.status));
    }
    out.reply
        .map_err(|e| format!("{call} 的标准输出不是单个 JSON 值：{e}"))
}

fn exchange(cmd: &mut Command, data: Vec<u8>) -> io::Result<Response> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ProcessGroupChild::spawn(cmd)?;
    let result = communicate(&mut child, data);
    if result.is_err() {
        child.kill_tree()?;
    }
    result
}

fn communicate(child: &mut ProcessGroupChild, data: Vec<u8>) -> io::Result<Response> {
    let mut stdin = child.take_stdin().expect("piped stdin");
    let stdout = child.take_stdout().expect("piped stdout");
    let mut stderr = child.take_stderr().expect("piped stderr");
    let writer = thread::Builder::new().spawn(move || stdin.write_all(&data))?;
    let reader = thread::Builder::new().spawn(move || {
        let mut pipe = stdout;
        let reply = read_frame(&mut pipe)
            .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()));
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
        TIMEOUT,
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
                TIMEOUT.as_secs()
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
    fn trailing_bytes_cannot_hide_behind_a_valid_maximum_size_frame() {
        let mut message = b"{}".to_vec();
        message.resize(MAX_FRAME, b' ');
        assert!(read_frame(message.as_slice()).is_ok());
        message.push(b'!');
        assert!(read_frame(message.as_slice()).unwrap_err().contains("超过"));
    }
}
