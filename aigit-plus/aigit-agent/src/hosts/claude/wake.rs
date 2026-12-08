//! Waking an idle Claude Code session through its cross-session messaging socket.
//!
//! Claude Code exports `CLAUDE_CODE_MESSAGING_SOCKET` and
//! `CLAUDE_CODE_MESSAGING_TOKEN` to hook processes. We record both via
//! `Host::wake_address`. Before sending, we verify in
//! `$HOME/.claude/sessions/*.json` that the socket still belongs to
//! `call.session` (a `/clear` keeps the socket but rotates `sessionId`) and
//! that `status` is `"idle"`, then send two newline-terminated JSON lines
//! (`auth` + `user`) and close the socket.

use crate::platform;
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SOCKET_ENV: &str = "CLAUDE_CODE_MESSAGING_SOCKET";
const TOKEN_ENV: &str = "CLAUDE_CODE_MESSAGING_TOKEN";
const CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const NO_ADDRESS_WHY: &str =
    "没有 Claude Code 的收件地址：hook 里没拿到 CLAUDE_CODE_MESSAGING_SOCKET";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct WakeAddress {
    pub(crate) socket: String,
    pub(crate) token: String,
    #[serde(default)]
    pub(crate) config_dir: Option<String>,
}

/// Read Claude Code's cross-session messaging socket, token, and optional
/// `CLAUDE_CONFIG_DIR` from the hook process environment. Returns `None` when
/// socket or token is absent or empty.
pub(super) fn wake_address() -> Option<String> {
    let socket = std::env::var(SOCKET_ENV).ok();
    let token = std::env::var(TOKEN_ENV).ok();
    let config_dir = std::env::var(CONFIG_DIR_ENV).ok();
    encode_address(socket.as_deref(), token.as_deref(), config_dir.as_deref())
}

/// Encode socket, token, and optional config_dir into the opaque JSON address
/// stored by the core.
pub(crate) fn encode_address(
    socket: Option<&str>,
    token: Option<&str>,
    config_dir: Option<&str>,
) -> Option<String> {
    let socket = socket.filter(|s| !s.is_empty())?;
    let token = token.filter(|s| !s.is_empty())?;
    let mut obj = json!({ "socket": socket, "token": token });
    if let Some(dir) = config_dir.filter(|s| !s.is_empty()) {
        obj["config_dir"] = json!(dir);
    }
    Some(obj.to_string())
}

/// Parse the JSON address previously returned by `wake_address`.
pub(crate) fn parse_address(address: Option<&str>) -> Result<WakeAddress, String> {
    let raw = address.ok_or_else(|| NO_ADDRESS_WHY.to_string())?;
    let parsed: WakeAddress =
        serde_json::from_str(raw).map_err(|_| "Claude Code 的收件地址格式不对".to_string())?;
    if parsed.socket.is_empty() || parsed.token.is_empty() {
        return Err("Claude Code 的收件地址格式不对".into());
    }
    Ok(parsed)
}

/// Resolve Claude Code's `sessions/` directory: `$CLAUDE_CONFIG_DIR/sessions`
/// when `CLAUDE_CONFIG_DIR` is set and non-empty, else `$HOME/.claude/sessions`.
pub(crate) fn resolve_sessions_dir(
    config_dir: Option<&OsStr>,
    home_dir: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(dir) = config_dir.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("sessions"));
    }
    let home =
        home_dir.ok_or_else(|| "找不到用户主目录，没法读 Claude Code 会话登记".to_string())?;
    Ok(home.join(".claude").join("sessions"))
}

/// Wake an idle Claude Code session by verifying its session registration file
/// and writing the `auth` + `user` JSON lines to its local messaging socket.
pub(super) fn wake(session: &str, address: Option<&str>, text: &str) -> Result<(), String> {
    if session.is_empty() {
        return Err("缺少会话号".into());
    }
    let addr = parse_address(address)?;
    let env_config = std::env::var_os(CONFIG_DIR_ENV);
    let config_dir = addr
        .config_dir
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(OsStr::new)
        .or(env_config.as_deref());
    let sessions_dir = resolve_sessions_dir(config_dir, platform::home_dir())?;
    verify_session_idle(&sessions_dir, &addr.socket, session)?;

    let payload = format_wire_messages(&addr.token, text);
    platform::send_local_socket(Path::new(&addr.socket), payload.as_bytes(), IO_TIMEOUT).map_err(
        |e| {
            if e.kind() == io::ErrorKind::Unsupported {
                "这个平台还不支持叫醒 Claude Code 会话".into()
            } else {
                format!(
                    "连不上或没能写入 Claude Code 收件套接字 {}：{e}",
                    addr.socket
                )
            }
        },
    )
}

/// Verify in `sessions_dir` (`~/.claude/sessions/*.json`) that the registration
/// file matching `socket` belongs to `session` and is currently `"idle"`.
pub(crate) fn verify_session_idle(
    sessions_dir: &Path,
    socket: &str,
    session: &str,
) -> Result<(), String> {
    if session.is_empty() {
        return Err("缺少会话号".into());
    }
    let entries = fs::read_dir(sessions_dir).map_err(|e| {
        format!(
            "读不了 Claude Code 会话目录 {}：{e}",
            sessions_dir.display()
        )
    })?;

    let mut files: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, name, entry.path()));
    }
    // Newest modification time first; tie-break by filename.
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (_, _, path) in files {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(sock) = obj.get("messagingSocketPath").and_then(Value::as_str) else {
            continue;
        };
        if sock != socket {
            continue;
        }
        let found_session = obj
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "Claude Code 会话登记里缺少 sessionId，视为与当前会话不符".to_string()
            })?;
        if found_session != session {
            return Err(format!(
                "Claude Code 会话号不符：登记的是 {found_session}，不是 {session}"
            ));
        }
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| "Claude Code 会话登记里缺少 status，无法确认是否闲着".to_string())?;
        if status != "idle" {
            return Err(format!(
                "Claude Code 会话现在不是空闲状态（{status}），不插话"
            ));
        }
        return Ok(());
    }

    Err(format!(
        "在 {} 里找不到这个 Claude Code 会话的登记文件",
        sessions_dir.display()
    ))
}

/// Format the two newline-terminated JSON lines sent to Claude Code's messaging socket.
pub(crate) fn format_wire_messages(token: &str, text: &str) -> String {
    let auth = json!({
        "type": "auth",
        "token": token,
    });
    let user = json!({
        "type": "user",
        "from": "aigit-agent",
        "message": {
            "role": "user",
            "content": text,
        },
    });
    format!("{auth}\n{user}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-agent-claude-wake-{label}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn encode_and_parse_address_roundtrip_and_reject_incomplete() {
        assert_eq!(encode_address(None, Some("tok"), None), None);
        assert_eq!(encode_address(Some("/tmp/s.sock"), None, None), None);
        assert_eq!(encode_address(Some(""), Some("tok"), None), None);
        assert_eq!(encode_address(Some("/tmp/s.sock"), Some(""), None), None);

        let encoded = encode_address(Some("/tmp/cc/s.sock"), Some("secret-tok"), None).unwrap();
        let parsed = parse_address(Some(&encoded)).unwrap();
        assert_eq!(
            parsed,
            WakeAddress {
                socket: "/tmp/cc/s.sock".into(),
                token: "secret-tok".into(),
                config_dir: None,
            }
        );

        let with_cfg = encode_address(
            Some("/tmp/cc/s.sock"),
            Some("secret-tok"),
            Some("/tmp/custom-claude"),
        )
        .unwrap();
        let parsed_cfg = parse_address(Some(&with_cfg)).unwrap();
        assert_eq!(
            parsed_cfg,
            WakeAddress {
                socket: "/tmp/cc/s.sock".into(),
                token: "secret-tok".into(),
                config_dir: Some("/tmp/custom-claude".into()),
            }
        );

        let err_none = parse_address(None).unwrap_err();
        assert_eq!(err_none, NO_ADDRESS_WHY);
        assert!(parse_address(Some("not-json")).is_err());
        assert!(parse_address(Some(r#"{"socket":"","token":"t"}"#)).is_err());
        assert!(parse_address(Some(r#"{"socket":"/tmp/s","token":""}"#)).is_err());
    }

    #[test]
    fn format_wire_messages_produces_two_json_lines() {
        let wire = format_wire_messages("tok-123", "第一行\n\"第二行\"");
        assert!(wire.ends_with('\n'));
        let lines: Vec<&str> = wire.lines().collect();
        assert_eq!(lines.len(), 2, "wire: {wire:?}");

        let auth: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(auth, json!({"type": "auth", "token": "tok-123"}));

        let user: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(
            user,
            json!({
                "type": "user",
                "from": "aigit-agent",
                "message": {
                    "role": "user",
                    "content": "第一行\n\"第二行\""
                }
            })
        );
    }

    #[test]
    fn verify_session_idle_matches_idle_and_rejects_busy_or_mismatch() {
        let dir = temp_dir("verify");
        // Unrelated non-json and corrupt json files must be skipped gracefully.
        fs::write(dir.join("notes.txt"), "ignore me").unwrap();
        fs::write(dir.join("broken.json"), "{not json").unwrap();
        fs::write(
            dir.join("1001.json"),
            json!({
                "sessionId": "sess-other",
                "cwd": "/tmp/other",
                "messagingSocketPath": "/tmp/other.sock",
                "status": "idle",
                "procStart": 100
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("1002.json"),
            json!({
                "sessionId": "sess-ok",
                "cwd": "/tmp/work",
                "messagingSocketPath": "/tmp/ok.sock",
                "status": "idle",
                "procStart": 200
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("1003.json"),
            json!({
                "sessionId": "sess-busy",
                "cwd": "/tmp/work",
                "messagingSocketPath": "/tmp/busy.sock",
                "status": "busy",
                "procStart": 300
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("1004.json"),
            json!({
                "messagingSocketPath": "/tmp/no-sess.sock",
                "status": "idle"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("1005.json"),
            json!({
                "sessionId": "sess-no-status",
                "messagingSocketPath": "/tmp/no-status.sock"
            })
            .to_string(),
        )
        .unwrap();

        assert!(verify_session_idle(&dir, "/tmp/ok.sock", "sess-ok").is_ok());

        let err_mismatch = verify_session_idle(&dir, "/tmp/ok.sock", "sess-old").unwrap_err();
        assert!(err_mismatch.contains("会话号不符"), "{err_mismatch}");

        let err_busy = verify_session_idle(&dir, "/tmp/busy.sock", "sess-busy").unwrap_err();
        assert!(err_busy.contains("busy"), "{err_busy}");

        assert!(verify_session_idle(&dir, "/tmp/no-sess.sock", "sess-x").is_err());
        assert!(verify_session_idle(&dir, "/tmp/no-status.sock", "sess-no-status").is_err());
        assert!(verify_session_idle(&dir, "/tmp/missing.sock", "sess-ok").is_err());

        let missing_dir = dir.join("does-not-exist");
        assert!(verify_session_idle(&missing_dir, "/tmp/ok.sock", "sess-ok").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_session_idle_prefers_newest_file_for_same_socket() {
        let dir = temp_dir("newest");
        fs::write(
            dir.join("100.json"),
            json!({
                "sessionId": "sess-stale",
                "messagingSocketPath": "/tmp/reused.sock",
                "status": "busy"
            })
            .to_string(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            dir.join("200.json"),
            json!({
                "sessionId": "sess-fresh",
                "messagingSocketPath": "/tmp/reused.sock",
                "status": "idle"
            })
            .to_string(),
        )
        .unwrap();

        assert!(verify_session_idle(&dir, "/tmp/reused.sock", "sess-fresh").is_ok());
        assert!(verify_session_idle(&dir, "/tmp/reused.sock", "sess-stale").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_sessions_dir_prefers_claude_config_dir() {
        let custom = resolve_sessions_dir(
            Some(OsStr::new("/tmp/custom-claude")),
            Some(PathBuf::from("/home/u")),
        )
        .unwrap();
        assert_eq!(custom, PathBuf::from("/tmp/custom-claude/sessions"));

        let fallback =
            resolve_sessions_dir(Some(OsStr::new("")), Some(PathBuf::from("/home/u"))).unwrap();
        assert_eq!(fallback, PathBuf::from("/home/u/.claude/sessions"));

        assert!(resolve_sessions_dir(None, None).is_err());
    }
}
