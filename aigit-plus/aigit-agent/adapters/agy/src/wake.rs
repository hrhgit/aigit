//! Waking an idle agy session through its local language server HTTP endpoint.
//!
//! Each agy process writes a log under `<app_data_dir>/log/cli-*.log`
//! (`<app_data_dir>` derived from `artifactDirectoryPath`/`transcriptPath`,
//! falling back to `$HOME/.gemini/antigravity-cli`) naming both the random
//! HTTP port it listens on and the `conversationId`s it serves. We find the
//! newest log mentioning `session`, read its HTTP port (ignoring HTTPS), and
//! send a `SendUserCascadeMessage` POST with the repository's CSRF token.
//! Only the paired base knows where and how to store it.

mod response;

use aigit_host_kit::contract::{HookEvent, Moment, WakeCall, WakeOutcome};
use aigit_host_kit::files::scan_dir_sorted;
use aigit_plugin_kit::{aigit, platform};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_LOGS: usize = 50;
/// Maximum head bytes scanned for the HTTP port (logged near startup, M-14).
const MAX_HEAD_BYTES: u64 = 128 * 1024;
/// Maximum tail bytes scanned for `session` in large logs (M-14).
const MAX_TAIL_BYTES: u64 = 1024 * 1024;
/// Total byte budget across all log files scanned in one wake lookup (M-14).
const MAX_TOTAL_SCAN_BYTES: u64 = 8 * 1024 * 1024;
/// Connect/read/write timeout for local loopback HTTP wake requests.
const LOCAL_TCP_TIMEOUT: Duration = Duration::from_secs(3);
// The base gives the entire wake five seconds, including local HTTP I/O.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(1);
const TOKEN_QUERY_FAILED: &str = "无法通过配套的 aigit-agent 查询 wake-token";
const NO_TOKEN_WHY: &str = "没有叫醒口令：启动 agy 时没带 aigit agent wake-token";
const PORT_MARKER: &str = "Language server listening on random port at ";
const ENDPOINT: &str = "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage";

enum LocalTcpError {
    Connect(io::Error),
    Write(io::Error),
}

fn send_local_tcp(port: u16, payload: &[u8]) -> Result<TcpStream, LocalTcpError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, LOCAL_TCP_TIMEOUT).map_err(LocalTcpError::Connect)?;
    let _ = stream.set_read_timeout(Some(LOCAL_TCP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(LOCAL_TCP_TIMEOUT));
    stream
        .write_all(payload)
        .and_then(|()| stream.flush())
        .map_err(LocalTcpError::Write)?;
    Ok(stream)
}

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

/// Match the hook entry's explicit override and sibling lookup. Never resolve
/// the base through PATH or relative to the session's working directory.
fn agent_program() -> Option<PathBuf> {
    let base = match std::env::var_os("AIGIT_AGENT_BIN") {
        Some(path) => PathBuf::from(path),
        None => {
            let program = platform::invoked_exe().ok()?;
            platform::find_in_dir(program.parent()?, "aigit-agent")?
        }
    };
    base.is_absolute().then_some(base)
}

fn query_wake_token(dir: &Path) -> Result<String, &'static str> {
    #[derive(Deserialize)]
    struct TokenReply {
        ok: bool,
        token: Option<String>,
    }

    if !dir.is_absolute() {
        return Err("叫醒请求需要工作目录的绝对路径");
    }
    let base = agent_program().ok_or(TOKEN_QUERY_FAILED)?;
    let mut cmd = aigit::command_with(dir, Some(base.as_os_str()));
    cmd.args(["wake-token", "--if-exists", "--json"]);
    // Keep both pipes and parse errors private. Only a fixed diagnostic may
    // reach the wake receipt, which the base persists in session status.
    let output = match platform::run_with_timeout(&mut cmd, None, Some(TOKEN_TIMEOUT)) {
        Ok(platform::TimedOutput::Completed(out)) if out.status.success() => out,
        Ok(platform::TimedOutput::TimedOut { .. }) => return Err("查询 wake-token 超时"),
        _ => return Err(TOKEN_QUERY_FAILED),
    };
    let reply: TokenReply =
        aigit_host_kit::frame::decode(&output.stdout).map_err(|_| TOKEN_QUERY_FAILED)?;
    if !reply.ok {
        return Err(TOKEN_QUERY_FAILED);
    }
    reply.token.ok_or(NO_TOKEN_WHY)
}

/// Wake an idle agy session by posting `text` to its local HTTP server.
/// Uses the cached port from `address` first; only rescans `log/` if the
/// cached port is missing or unreachable before sending.
pub(super) fn wake(call: &WakeCall) -> WakeOutcome {
    let queried;
    let token = if let Some(token) = call.token {
        token
    } else {
        queried = match query_wake_token(call.dir) {
            Ok(token) => token,
            Err(why) => return WakeOutcome::Failed(why.into()),
        };
        &queried
    };
    if token.trim().is_empty() || token.chars().any(char::is_control) {
        return WakeOutcome::Failed("叫醒口令格式不对".into());
    }
    let addr = parse_address(call.address);
    if let Some(cached_port) = addr.port {
        match post_message_classified(cached_port, call.session, token, call.text) {
            Ok(outcome) => return outcome,
            Err(connect_err) => {
                // Cached port is unreachable (e.g. agy restarted): fall back to log scan.
                let Ok((log_dir, cli_only)) = resolve_log_dir(addr.app_dir.as_deref()) else {
                    return WakeOutcome::Failed(connect_err);
                };
                let Ok(fresh_port) = find_port_in_dir_filtered(&log_dir, call.session, cli_only)
                else {
                    return WakeOutcome::Failed(connect_err);
                };
                if fresh_port == cached_port {
                    return WakeOutcome::Failed(connect_err);
                }
                return post_message_classified(fresh_port, call.session, token, call.text)
                    .unwrap_or_else(WakeOutcome::Failed);
            }
        }
    }
    let (log_dir, cli_only) = match resolve_log_dir(addr.app_dir.as_deref()) {
        Ok(v) => v,
        Err(e) => return WakeOutcome::Failed(e),
    };
    let port = match find_port_in_dir_filtered(&log_dir, call.session, cli_only) {
        Ok(p) => p,
        Err(e) => return WakeOutcome::Failed(e),
    };
    post_message_classified(port, call.session, token, call.text)
        .unwrap_or_else(WakeOutcome::Failed)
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

/// Only a connection failure is safe to retry against another port.
fn post_message_classified(
    port: u16,
    session: &str,
    token: &str,
    text: &str,
) -> Result<WakeOutcome, String> {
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
            return Err(format!("连不上本机 agy 端口 {port}：{err}"));
        }
        Err(LocalTcpError::Write(err)) => {
            return Ok(WakeOutcome::Failed(format!("往 agy 发消息失败：{err}")));
        }
    };

    let mut outcome = response::read_status(stream);
    // A rejected request can echo its header in the response body.
    if let WakeOutcome::Failed(why) | WakeOutcome::Unconfirmed(why) = &mut outcome
        && why.contains(token)
    {
        *why = why.replace(token, "[已隐藏]");
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use tempfile::tempdir;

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
        let dir = tempdir().unwrap();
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
        let dir = tempdir().unwrap();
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
        let dir = tempdir().unwrap();
        let log = dir.path().join("cli-20261207_130000.log");
        let mut f = File::create(&log).unwrap();
        writeln!(
            f,
            "server.go:1427] Language server listening on random port at 45678 for HTTP"
        )
        .unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..48 {
            f.write_all(&chunk).unwrap();
        }
        writeln!(f, "\ncascadeId: sess-at-tail").unwrap();
        drop(f);

        assert_eq!(find_port_in_dir(dir.path(), "sess-at-tail").unwrap(), 45678);
        let mut budget = MAX_TOTAL_SCAN_BYTES;
        assert_eq!(scan_log_bounded(&log, "sess-missing", &mut budget), None);
        let consumed = MAX_TOTAL_SCAN_BYTES - budget;
        assert!(
            consumed <= MAX_HEAD_BYTES + MAX_TAIL_BYTES,
            "consumed {consumed} bytes"
        );
    }

    #[test]
    fn in_process_token_is_checked_before_any_lookup_or_delivery() {
        let call = WakeCall {
            session: "s1",
            dir: Path::new(""),
            address: None,
            token: Some("invalid\r\nheader"),
            data: Path::new(""),
            text: "hi",
        };
        assert_eq!(wake(&call), WakeOutcome::Failed("叫醒口令格式不对".into()));
    }
}
