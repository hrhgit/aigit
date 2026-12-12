//! Waking an idle agy session through its local language server HTTP endpoint.
//!
//! Each agy process writes a log under `<app_data_dir>/log/cli-*.log`
//! (`<app_data_dir>` derived from `artifactDirectoryPath`/`transcriptPath`,
//! falling back to `$HOME/.gemini/antigravity-cli`) naming both the random
//! HTTP port it listens on and the `conversationId`s it serves. We find the
//! newest log mentioning `session`, read its HTTP port (ignoring HTTPS), and
//! send a `SendUserCascadeMessage` POST with the CSRF token the user passed
//! via `ANTIGRAVITY_SERVER_CSRF_TOKEN`.

use crate::contract::{HookEvent, Moment, WakeOutcome};
use crate::hosts::util::{LocalTcpError, is_io_timeout, scan_dir_sorted, send_local_tcp};
use crate::platform;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};

const MAX_LOGS: usize = 50;
/// Maximum head bytes scanned for the HTTP port (logged near startup, M-14).
const MAX_HEAD_BYTES: u64 = 128 * 1024;
/// Maximum tail bytes scanned for `session` in large logs (M-14).
const MAX_TAIL_BYTES: u64 = 1024 * 1024;
/// Total byte budget across all log files scanned in one wake lookup (M-14).
const MAX_TOTAL_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const NO_TOKEN_WHY: &str = "没有叫醒口令：启动 agy 时没带 aigit agent wake-token";
const MAX_ERROR_BODY: usize = 512;
const PORT_MARKER: &str = "Language server listening on random port at ";
const ENDPOINT: &str = "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage";

/// Opaque JSON address stored in `session.wake_to` for agy: caches both
/// `<app_data_dir>` (when non-default) and the discovered HTTP listening port
/// so later wakes connect directly without re-scanning logs unless unreachable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WakeAddress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) app_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) port: Option<u16>,
}

pub(crate) fn parse_address(raw: Option<&str>) -> WakeAddress {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return WakeAddress::default();
    };
    if trimmed.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<WakeAddress>(trimmed)
    {
        return WakeAddress {
            app_dir: parsed
                .app_dir
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            port: parsed.port.filter(|p| *p > 0),
        };
    }
    WakeAddress {
        app_dir: Some(trimmed.to_string()),
        port: None,
    }
}

pub(crate) fn encode_address(addr: &WakeAddress) -> Option<String> {
    if addr.port.is_some() {
        serde_json::to_string(addr).ok()
    } else {
        addr.app_dir.clone()
    }
}

/// Derive agy's `<app_data_dir>` from `artifactDirectoryPath` or
/// `transcriptPath` in a hook payload (parent of the `brain` directory), so
/// non-default app data directories (IDE / desktop / custom CLI) locate their
/// own `log/` folder when waking.
pub(super) fn wake_address(raw: &Value) -> Option<String> {
    let obj = raw.as_object()?;
    for key in ["artifactDirectoryPath", "transcriptPath"] {
        if let Some(path) = obj.get(key).and_then(Value::as_str)
            && let Some(app_dir) = app_data_dir_from_path(Path::new(path))
        {
            return Some(app_dir.to_string_lossy().into_owned());
        }
    }
    None
}

/// Whether [`wake_address_with_prev`] needs to scan agy logs on disk
/// (expensive I/O that must run outside the directory lock).
pub(super) fn needs_log_scan(event: &HookEvent, prev: Option<&str>) -> bool {
    if !matches!(event.moment, Moment::SessionStart | Moment::TurnEnd) {
        return false;
    }
    if event.session.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    let prev_addr = parse_address(prev);
    let event_app_dir = wake_address(&event.raw);
    let app_dir_changed = event_app_dir.is_some() && event_app_dir != prev_addr.app_dir;
    !(prev_addr.port.is_some() && !app_dir_changed)
}

/// Resolve agy's `wake_to`, caching the discovered HTTP port once per session
/// on `SessionStart`/`TurnEnd` without rescanning logs on hot tool hooks or
/// overwriting an already-cached port.
pub(super) fn wake_address_with_prev(event: &HookEvent, prev: Option<&str>) -> Option<String> {
    let prev_addr = parse_address(prev);
    let event_app_dir = wake_address(&event.raw);
    let app_dir = event_app_dir.clone().or(prev_addr.app_dir.clone());
    let app_dir_changed = event_app_dir.is_some() && event_app_dir != prev_addr.app_dir;
    if prev_addr.port.is_some() && !app_dir_changed {
        return None;
    }
    let mut port = None;
    if matches!(event.moment, Moment::SessionStart | Moment::TurnEnd)
        && let Some(session) = event.session.as_deref().filter(|s| !s.is_empty())
        && let Ok((log_dir, cli_only)) = resolve_log_dir(app_dir.as_deref())
    {
        port = find_port_in_dir_filtered(&log_dir, session, cli_only).ok();
    }
    let next = WakeAddress { app_dir, port };
    if next == prev_addr {
        return None;
    }
    encode_address(&next)
}

pub(crate) fn app_data_dir_from_path(path: &Path) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        if matches!(comp, Component::Normal(name) if name == "brain") {
            return (!prefix.as_os_str().is_empty()).then_some(prefix);
        }
        prefix.push(comp.as_os_str());
    }
    None
}

enum PostOutcome {
    Delivered,
    ConnectFailed(String),
    Failed(String),
    Uncertain(String),
}

impl PostOutcome {
    fn into_wake(self) -> WakeOutcome {
        match self {
            PostOutcome::Delivered => WakeOutcome::Delivered,
            PostOutcome::ConnectFailed(e) | PostOutcome::Failed(e) => WakeOutcome::Failed(e),
            PostOutcome::Uncertain(e) => WakeOutcome::Uncertain(e),
        }
    }
}

/// Wake an idle agy session by posting `text` to its local HTTP server.
/// Uses the cached port from `address` first; only rescans `log/` if the
/// cached port is missing or unreachable before sending.
pub(super) fn wake(
    session: &str,
    address: Option<&str>,
    token: Option<&str>,
    text: &str,
) -> WakeOutcome {
    let Some(token) = token else {
        return WakeOutcome::Failed(NO_TOKEN_WHY.to_string());
    };
    if token.contains(['\r', '\n']) {
        return WakeOutcome::Failed("叫醒口令格式不对".into());
    }
    let addr = parse_address(address);
    if let Some(cached_port) = addr.port {
        match post_message_classified(cached_port, session, token, text) {
            PostOutcome::Delivered => return WakeOutcome::Delivered,
            PostOutcome::Failed(e) => return WakeOutcome::Failed(e),
            PostOutcome::Uncertain(e) => return WakeOutcome::Uncertain(e),
            PostOutcome::ConnectFailed(connect_err) => {
                // Cached port is unreachable (e.g. agy restarted): fall back to log scan.
                let Ok((log_dir, cli_only)) = resolve_log_dir(addr.app_dir.as_deref()) else {
                    return WakeOutcome::Failed(connect_err);
                };
                let Ok(fresh_port) = find_port_in_dir_filtered(&log_dir, session, cli_only) else {
                    return WakeOutcome::Failed(connect_err);
                };
                if fresh_port == cached_port {
                    return WakeOutcome::Failed(connect_err);
                }
                return post_message_classified(fresh_port, session, token, text).into_wake();
            }
        }
    }
    let (log_dir, cli_only) = match resolve_log_dir(addr.app_dir.as_deref()) {
        Ok(v) => v,
        Err(e) => return WakeOutcome::Failed(e),
    };
    let port = match find_port_in_dir_filtered(&log_dir, session, cli_only) {
        Ok(p) => p,
        Err(e) => return WakeOutcome::Failed(e),
    };
    post_message_classified(port, session, token, text).into_wake()
}

fn resolve_log_dir(address: Option<&str>) -> Result<(PathBuf, bool), String> {
    if let Some(app_dir) = address.map(str::trim).filter(|s| !s.is_empty()) {
        let app_dir = PathBuf::from(app_dir);
        let cli_only = app_dir.file_name().is_some_and(|n| n == "antigravity-cli");
        return Ok((app_dir.join("log"), cli_only));
    }
    let home =
        platform::home_dir().ok_or_else(|| "找不到用户主目录，没法读 agy 日志".to_string())?;
    Ok((
        home.join(".gemini").join("antigravity-cli").join("log"),
        true,
    ))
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
#[cfg(test)]
pub(crate) fn find_port_in_dir(log_dir: &Path, session: &str) -> Result<u16, String> {
    find_port_in_dir_filtered(log_dir, session, true)
}

fn find_port_in_dir_filtered(log_dir: &Path, session: &str, cli_only: bool) -> Result<u16, String> {
    if session.is_empty() {
        return Err("缺少会话号".into());
    }
    // Newest modification time first; tie-break by filename (`cli-YYYYMMDD_HHMMSS.log`).
    let logs = scan_dir_sorted(log_dir, true, Some(MAX_LOGS), |name, _| {
        name.ends_with(".log") && (!cli_only || name.starts_with("cli-"))
    })
    .map_err(|e| format!("读不了 agy 日志目录 {}：{e}", log_dir.display()))?;

    let mut remaining_budget = MAX_TOTAL_SCAN_BYTES;
    for path in logs {
        if remaining_budget == 0 {
            break;
        }
        if let Some(port) = scan_log_bounded(&path, session, &mut remaining_budget) {
            return Ok(port);
        }
    }
    Err(format!("在 agy 日志里找不到会话 {session} 的 HTTP 端口"))
}

/// Bounded scan of one agy log file (M-14): reads at most `MAX_HEAD_BYTES` from
/// the start (where the HTTP listening port is logged), and if the port is
/// present but `session` was not yet seen, scans at most `MAX_TAIL_BYTES` from
/// the end (deducting all bytes read from `budget`).
fn scan_log_bounded(path: &Path, session: &str, budget: &mut u64) -> Option<u16> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 || *budget == 0 {
        return None;
    }
    let head_cap = len.min(MAX_HEAD_BYTES).min(*budget);
    let mut head_buf = Vec::with_capacity(head_cap as usize);
    (&file).take(head_cap).read_to_end(&mut head_buf).ok()?;
    *budget = budget.saturating_sub(head_buf.len() as u64);

    let head_text = String::from_utf8_lossy(&head_buf);
    let mut port = parse_http_port(&head_text);
    let mut found_session = head_text.contains(session);
    if found_session && let Some(p) = port {
        return Some(p);
    }
    let after_head = head_buf.len() as u64;
    if after_head >= len || *budget == 0 {
        return None;
    }
    // For large logs (> head + tail), the HTTP port is emitted at server startup;
    // if absent in the first 128 KiB, skip scanning the tail.
    let remaining_file = len - after_head;
    if port.is_none() && remaining_file > MAX_TAIL_BYTES {
        return None;
    }
    let tail_len = remaining_file.min(MAX_TAIL_BYTES).min(*budget);
    let tail_start = len - tail_len;
    if tail_start > after_head && file.seek(SeekFrom::Start(tail_start)).is_err() {
        return None;
    }
    let mut tail_buf = Vec::with_capacity(tail_len as usize);
    (&file).take(tail_len).read_to_end(&mut tail_buf).ok()?;
    *budget = budget.saturating_sub(tail_buf.len() as u64);
    let tail_text = String::from_utf8_lossy(&tail_buf);
    if port.is_none() {
        port = parse_http_port(&tail_text);
    }
    if !found_session {
        found_session = tail_text.contains(session);
        // Handle a session id straddling the boundary between contiguous head & tail.
        if !found_session && tail_start == after_head {
            let overlap = session.len().saturating_sub(1);
            let h_start = head_buf.len().saturating_sub(overlap);
            let t_end = tail_buf.len().min(overlap);
            let mut seam = Vec::with_capacity((head_buf.len() - h_start) + t_end);
            seam.extend_from_slice(&head_buf[h_start..]);
            seam.extend_from_slice(&tail_buf[..t_end]);
            found_session = String::from_utf8_lossy(&seam).contains(session);
        }
    }
    if found_session { port } else { None }
}

fn post_message_classified(port: u16, session: &str, token: &str, text: &str) -> PostOutcome {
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
    let stream = match send_local_tcp(port, request.as_bytes()) {
        Ok(stream) => stream,
        Err(LocalTcpError::Connect(err)) => {
            return PostOutcome::ConnectFailed(format!("连不上本机 agy 端口 {port}：{err}"));
        }
        Err(LocalTcpError::Write(err)) => {
            return PostOutcome::Failed(format!("往 agy 发消息失败：{err}"));
        }
    };

    read_status(stream)
}

fn read_status(stream: TcpStream) -> PostOutcome {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = match reader.read_line(&mut status_line) {
        Ok(n) => n,
        Err(e) if is_io_timeout(&e) => {
            return PostOutcome::Uncertain(format!("没读到 agy 的回复：{e}"));
        }
        Err(e) => return PostOutcome::Failed(format!("没读到 agy 的回复：{e}")),
    };
    if n == 0 {
        return PostOutcome::Failed("agy 关闭了连接，没有返回状态行".into());
    }
    let Some(code) = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
    else {
        return PostOutcome::Failed(format!("看不懂 agy 的 HTTP 状态行：{}", status_line.trim()));
    };

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = match reader.read_line(&mut line) {
            Ok(read) => read,
            Err(e) if is_io_timeout(&e) => {
                return PostOutcome::Uncertain(format!("没读完 agy 的响应头：{e}"));
            }
            Err(e) => return PostOutcome::Failed(format!("没读完 agy 的响应头：{e}")),
        };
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
        return PostOutcome::Delivered;
    }

    let detail = read_error_body(&mut reader, content_length);
    if detail.is_empty() {
        PostOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）"))
    } else {
        PostOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）：{detail}"))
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
    use crate::hosts::util::TestTempDir;
    use std::fs;
    use std::io::Write;
    use std::time::Duration;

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
        let dir = TestTempDir::new("agy-wake-newest");
        let old = dir.path().join("cli-20261207_100000.log");
        let newer_match = dir.path().join("cli-20261207_110000.log");
        let newest_other = dir.path().join("cli-20261207_120000.log");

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

        assert_eq!(find_port_in_dir(dir.path(), "sess-abc").unwrap(), 40002);
        assert_eq!(find_port_in_dir(dir.path(), "sess-other").unwrap(), 40003);
        assert!(find_port_in_dir(dir.path(), "sess-missing").is_err());
    }

    #[test]
    fn find_port_skips_https_only_log_and_non_cli_files() {
        let dir = TestTempDir::new("agy-wake-https-skip");
        fs::write(
            dir.path().join("other.log"),
            "server.go:1427] Language server listening on random port at 41000 for HTTP\nsess-1\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("cli-20261207_100000.log"),
            "server.go:1420] Language server listening on random port at 42000 for HTTPS (gRPC)\nsess-1\n",
        )
        .unwrap();

        assert!(find_port_in_dir(dir.path(), "sess-1").is_err());
    }

    #[test]
    fn wake_address_derives_app_data_dir_from_brain_paths() {
        let from_artifact = wake_address(&json!({
            "artifactDirectoryPath": "/home/u/.gemini/antigravity-ide/brain/conv-1"
        }));
        assert_eq!(
            from_artifact.as_deref(),
            Some("/home/u/.gemini/antigravity-ide")
        );

        let from_transcript = wake_address(&json!({
            "transcriptPath": "/home/u/.gemini/antigravity/brain/conv-1/.system_generated/logs/transcript.jsonl"
        }));
        assert_eq!(
            from_transcript.as_deref(),
            Some("/home/u/.gemini/antigravity")
        );

        assert_eq!(wake_address(&json!({"cwd": "/tmp/work"})), None);
    }

    #[test]
    fn bounded_scan_finds_session_at_tail_of_large_log_and_respects_budget() {
        let dir = TestTempDir::new("agy-wake-bounded-large");
        let log = dir.path().join("cli-20261207_130000.log");
        let mut f = File::create(&log).unwrap();
        writeln!(
            f,
            "server.go:1427] Language server listening on random port at 45678 for HTTP"
        )
        .unwrap();
        // Write 3 MiB of padding between header and tail so head + tail skips the middle.
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..48 {
            f.write_all(&chunk).unwrap();
        }
        writeln!(f, "\ncascadeId: sess-at-tail").unwrap();
        drop(f);

        assert_eq!(find_port_in_dir(dir.path(), "sess-at-tail").unwrap(), 45678);
        // Miss must consume at most MAX_HEAD_BYTES + MAX_TAIL_BYTES, not the entire 3+ MiB.
        let mut budget = MAX_TOTAL_SCAN_BYTES;
        assert_eq!(scan_log_bounded(&log, "sess-missing", &mut budget), None);
        let consumed = MAX_TOTAL_SCAN_BYTES - budget;
        assert!(
            consumed <= MAX_HEAD_BYTES + MAX_TAIL_BYTES,
            "consumed {consumed} bytes"
        );
    }
}
