//! Waking an idle agy session through its local language server HTTP endpoint.
//!
//! Each agy process writes a log under `<app_data_dir>/log/cli-*.log`
//! (`<app_data_dir>` derived from `artifactDirectoryPath`/`transcriptPath`,
//! falling back to `$HOME/.gemini/antigravity-cli`) naming both the random
//! HTTP port it listens on and the `conversationId`s it serves. We find the
//! newest log mentioning `session`, read its HTTP port (ignoring HTTPS), and
//! send a `SendUserCascadeMessage` POST with the CSRF token the user passed
//! via `ANTIGRAVITY_SERVER_CSRF_TOKEN`.

use crate::platform;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_LOGS: usize = 50;
/// Maximum head bytes scanned for the HTTP port (logged near startup, M-14).
const MAX_HEAD_BYTES: u64 = 128 * 1024;
/// Maximum tail bytes scanned for `session` in large logs (M-14).
const MAX_TAIL_BYTES: u64 = 1024 * 1024;
/// Total byte budget across all log files scanned in one wake lookup (M-14).
const MAX_TOTAL_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const NO_TOKEN_WHY: &str = "没有叫醒口令：启动 agy 时没带 aigit agent wake-token";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ERROR_BODY: usize = 512;
const PORT_MARKER: &str = "Language server listening on random port at ";
const ENDPOINT: &str = "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage";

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

/// Wake an idle agy session by posting `text` to its local HTTP server.
pub(super) fn wake(
    session: &str,
    address: Option<&str>,
    token: Option<&str>,
    text: &str,
) -> Result<(), String> {
    let token = token.ok_or_else(|| NO_TOKEN_WHY.to_string())?;
    if token.contains(['\r', '\n']) {
        return Err("叫醒口令格式不对".into());
    }
    let (log_dir, cli_only) = resolve_log_dir(address)?;
    let port = find_port_in_dir_filtered(&log_dir, session, cli_only)?;
    post_message(port, session, token, text)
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
    let entries = fs::read_dir(log_dir)
        .map_err(|e| format!("读不了 agy 日志目录 {}：{e}", log_dir.display()))?;
    let mut logs: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".log") || (cli_only && !name.starts_with("cli-")) {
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

    let mut remaining_budget = MAX_TOTAL_SCAN_BYTES;
    for (_, _, path) in logs {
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
    fn m14_bounded_scan_finds_session_at_tail_of_large_log_and_respects_budget() {
        let dir = temp_dir("bounded-large");
        let log = dir.join("cli-20261207_130000.log");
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

        assert_eq!(find_port_in_dir(&dir, "sess-at-tail").unwrap(), 45678);
        // Miss must consume at most MAX_HEAD_BYTES + MAX_TAIL_BYTES, not the entire 3+ MiB.
        let mut budget = MAX_TOTAL_SCAN_BYTES;
        assert_eq!(scan_log_bounded(&log, "sess-missing", &mut budget), None);
        let consumed = MAX_TOTAL_SCAN_BYTES - budget;
        assert!(
            consumed <= MAX_HEAD_BYTES + MAX_TAIL_BYTES,
            "consumed {consumed} bytes"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
