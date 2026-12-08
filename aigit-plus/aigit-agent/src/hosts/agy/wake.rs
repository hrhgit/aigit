//! Waking an idle agy session through its local language server HTTP endpoint.
//!
//! Each agy process writes a log under `$HOME/.gemini/antigravity-cli/log/`
//! naming both the random HTTP port it listens on and the `conversationId`s it
//! serves. We find the newest log mentioning `session`, read its HTTP port
//! (ignoring HTTPS), and send a `SendUserCascadeMessage` POST with the CSRF
//! token the user passed via `ANTIGRAVITY_SERVER_CSRF_TOKEN`.

use crate::platform;
use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_LOGS: usize = 50;
const NO_TOKEN_WHY: &str = "没有叫醒口令：启动 agy 时没带 aigit agent wake-token";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ERROR_BODY: usize = 512;
const PORT_MARKER: &str = "Language server listening on random port at ";
const ENDPOINT: &str = "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage";

/// Wake an idle agy session by posting `text` to its local HTTP server.
pub(super) fn wake(session: &str, token: Option<&str>, text: &str) -> Result<(), String> {
    let token = token.ok_or_else(|| NO_TOKEN_WHY.to_string())?;
    if token.contains(['\r', '\n']) {
        return Err("叫醒口令格式不对".into());
    }
    let home =
        platform::home_dir().ok_or_else(|| "找不到用户主目录，没法读 agy 日志".to_string())?;
    let log_dir = home.join(".gemini").join("antigravity-cli").join("log");
    let port = find_port_in_dir(&log_dir, session)?;
    post_message(port, session, token, text)
}

/// Extract the HTTP listening port from a single agy log's text.
/// Lines ending in `for HTTPS ...` are ignored.
pub(crate) fn parse_http_port(log_content: &str) -> Option<u16> {
    for line in log_content.lines() {
        let Some((_, after)) = line.split_once(PORT_MARKER) else {
            continue;
        };
        let digits_end = after
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after.len());
        if digits_end == 0 {
            continue;
        }
        let rest = &after[digits_end..];
        let is_http = rest
            .strip_prefix(" for HTTP")
            .is_some_and(|tail| tail.is_empty() || !tail.as_bytes()[0].is_ascii_alphabetic());
        if !is_http {
            continue;
        }
        if let Ok(port) = after[..digits_end].parse::<u16>()
            && port > 0
        {
            return Some(port);
        }
    }
    None
}

/// Find the HTTP port for `session` by scanning at most `MAX_LOGS` newest
/// `cli-*.log` files in `log_dir` (newest modification time first).
pub(crate) fn find_port_in_dir(log_dir: &Path, session: &str) -> Result<u16, String> {
    if session.is_empty() {
        return Err("缺少会话号".into());
    }
    let entries = fs::read_dir(log_dir)
        .map_err(|e| format!("读不了 agy 日志目录 {}：{e}", log_dir.display()))?;
    let mut logs: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cli-") || !name.ends_with(".log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        logs.push((modified, name, entry.path()));
    }
    // Newest modification time first; tie-break by filename (`cli-YYYYMMDD_HHMMSS.log`).
    logs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    logs.truncate(MAX_LOGS);

    for (_, _, path) in logs {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains(session) {
            continue;
        }
        if let Some(port) = parse_http_port(&text) {
            return Ok(port);
        }
    }
    Err(format!("在 agy 日志里找不到会话 {session} 的 HTTP 端口"))
}

fn post_message(port: u16, session: &str, token: &str, text: &str) -> Result<(), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
        .map_err(|e| format!("连不上本机 agy 端口 {port}：{e}"))?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let body = json!({
        "cascadeId": session,
        "items": [{"text": text}],
        "deliveryStrategy": "DELIVERY_STRATEGY_WHEN_IDLE",
    })
    .to_string();

    let request = format!(
        "POST {ENDPOINT} HTTP/1.1\r\n\
         Host: localhost:{port}\r\n\
         Content-Type: application/json\r\n\
         x-antigravity-csrf-token: {token}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("往 agy 发消息失败：{e}"))?;

    read_status(stream)
}

fn read_status(stream: TcpStream) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| format!("没读到 agy 的回复：{e}"))?;
    if n == 0 {
        return Err("agy 关闭了连接，没有返回状态行".into());
    }
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("看不懂 agy 的 HTTP 状态行：{}", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("没读完 agy 的响应头：{e}"))?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().ok();
        }
    }

    if code == 200 {
        return Ok(());
    }

    let detail = read_error_body(&mut reader, content_length);
    if detail.is_empty() {
        Err(format!("agy 拒绝了叫醒请求（HTTP {code}）"))
    } else {
        Err(format!("agy 拒绝了叫醒请求（HTTP {code}）：{detail}"))
    }
}

fn read_error_body(reader: &mut BufReader<TcpStream>, content_length: Option<usize>) -> String {
    let limit = content_length.unwrap_or(MAX_ERROR_BODY).min(MAX_ERROR_BODY);
    if limit == 0 {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = reader.take(limit as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-agent-agy-wake-{label}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_http_port_ignores_https_and_picks_http() {
        let log = "\
I0401 10:00:00.000000 123 server.go:1420] Language server listening on random port at 51111 for HTTPS (gRPC)\n\
I0401 10:00:00.001000 123 server.go:1427] Language server listening on random port at 46649 for HTTP\n";
        assert_eq!(parse_http_port(log), Some(46649));

        let https_only = "I0401 10:00:00 123 server.go:1420] Language server listening on random port at 51111 for HTTPS (gRPC)\n";
        assert_eq!(parse_http_port(https_only), None);
    }

    #[test]
    fn find_port_picks_newest_log_with_session_and_skips_unrelated() {
        let dir = temp_dir("newest");
        let old = dir.join("cli-20261207_100000.log");
        let newer_match = dir.join("cli-20261207_110000.log");
        let newest_other = dir.join("cli-20261207_120000.log");

        fs::write(
            &old,
            "server.go:1427] Language server listening on random port at 40001 for HTTP\nconv=sess-abc\n",
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            &newer_match,
            "server.go:1420] Language server listening on random port at 49999 for HTTPS (gRPC)\n\
             server.go:1427] Language server listening on random port at 40002 for HTTP\n\
             cascadeId: sess-abc\n",
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            &newest_other,
            "server.go:1427] Language server listening on random port at 40003 for HTTP\n\
             cascadeId: sess-other\n",
        )
        .unwrap();

        assert_eq!(find_port_in_dir(&dir, "sess-abc").unwrap(), 40002);
        assert_eq!(find_port_in_dir(&dir, "sess-other").unwrap(), 40003);
        assert!(find_port_in_dir(&dir, "sess-missing").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_port_skips_https_only_log_and_non_cli_files() {
        let dir = temp_dir("https-skip");
        fs::write(
            dir.join("other.log"),
            "server.go:1427] Language server listening on random port at 41000 for HTTP\nsess-1\n",
        )
        .unwrap();
        fs::write(
            dir.join("cli-20261207_100000.log"),
            "server.go:1420] Language server listening on random port at 42000 for HTTPS (gRPC)\nsess-1\n",
        )
        .unwrap();

        assert!(find_port_in_dir(&dir, "sess-1").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
