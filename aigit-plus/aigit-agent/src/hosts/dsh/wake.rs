//! Waking an idle dsh session through the bridge's local TCP wake endpoint.
//!
//! The `hosts/dsh/` Cordis bundle listens on `127.0.0.1:<random port>` with a
//! per-process random hex token and attaches `aigit_wake: {port, token}` to
//! every hook payload. We persist that JSON string via `Host::wake_address`
//! and send one line of JSON (`{token, session, text}\n`) when the session is
//! idle.

use crate::contract::HookEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const NO_ADDRESS_WHY: &str = "没有 dsh 叫醒入口：dsh 桥接没开入口或者版本太旧";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WakeAddress {
    pub(crate) port: u16,
    pub(crate) token: String,
}

#[derive(Deserialize)]
struct WakeResponse {
    ok: bool,
    #[serde(default)]
    why: Option<String>,
}

/// Extract `aigit_wake: {port, token}` from a dsh hook payload and serialize it
/// as a JSON string for the core to store. Returns `None` when absent or
/// malformed so any previously recorded address is kept.
pub(super) fn wake_address(event: &HookEvent) -> Option<String> {
    let raw = event.raw.get("aigit_wake")?;
    let addr = parse_address_value(raw)?;
    serde_json::to_string(&addr).ok()
}

/// Parse the serialized wake address returned by [`wake_address`].
pub(crate) fn parse_address(raw: &str) -> Result<WakeAddress, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("dsh 叫醒入口地址格式不对：{e}"))?;
    parse_address_value(&value).ok_or_else(|| "dsh 叫醒入口地址缺少有效端口或口令".into())
}

fn parse_address_value(value: &Value) -> Option<WakeAddress> {
    let obj = value.as_object()?;
    let port_u64 = obj.get("port")?.as_u64()?;
    let port = u16::try_from(port_u64).ok().filter(|p| *p > 0)?;
    let token = obj.get("token")?.as_str()?;
    if token.is_empty() {
        return None;
    }
    Some(WakeAddress {
        port,
        token: token.to_owned(),
    })
}

/// Wake an idle dsh session by sending one JSON line to its bridge TCP endpoint.
pub(super) fn wake(session: &str, address: Option<&str>, text: &str) -> Result<(), String> {
    let raw = address
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| NO_ADDRESS_WHY.to_string())?;
    let addr = parse_address(raw)?;
    send_request(&addr, session, text)
}

fn send_request(addr: &WakeAddress, session: &str, text: &str) -> Result<(), String> {
    let socket = SocketAddr::from(([127, 0, 0, 1], addr.port));
    let mut stream = TcpStream::connect_timeout(&socket, IO_TIMEOUT)
        .map_err(|e| format!("连不上本机 dsh 叫醒入口（端口 {}）：{e}", addr.port))?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut line = json!({
        "token": addr.token,
        "session": session,
        "text": text,
    })
    .to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("往 dsh 叫醒入口发请求失败：{e}"))?;

    read_response(stream)
}

fn read_response(stream: TcpStream) -> Result<(), String> {
    let mut reader = BufReader::new(stream).take(MAX_RESPONSE_BYTES);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("没读到 dsh 叫醒入口的回复：{e}"))?;
    if n == 0 {
        return Err("dsh 叫醒入口关闭了连接，没有返回结果".into());
    }
    let trimmed = line.trim();
    let resp: WakeResponse = serde_json::from_str(trimmed)
        .map_err(|_| format!("看不懂 dsh 叫醒入口的回复：{trimmed}"))?;
    if resp.ok {
        return Ok(());
    }
    match resp.why.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(why) => Err(format!("dsh 拒绝了叫醒请求：{why}")),
        None => Err("dsh 拒绝了叫醒请求".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Host, Moment};
    use crate::hosts::dsh::Dsh;

    fn event_with_raw(raw: Value) -> HookEvent {
        HookEvent {
            host: "dsh".into(),
            moment: Moment::SessionStart,
            hook_name: "session-start".into(),
            session: Some("session-1".into()),
            subagent: None,
            cwd: None,
            tool: None,
            turn_end: None,
            raw,
        }
    }

    #[test]
    fn wake_address_extracts_and_roundtrips_valid_endpoint() {
        let ev = event_with_raw(json!({
            "hook": "session-start",
            "session_id": "session-1",
            "aigit_wake": { "port": 43210, "token": "deadbeef" }
        }));
        let encoded = Dsh.wake_address(&ev).expect("valid wake address");
        let parsed = parse_address(&encoded).expect("parse roundtrip");
        assert_eq!(
            parsed,
            WakeAddress {
                port: 43210,
                token: "deadbeef".into(),
            }
        );
    }

    #[test]
    fn wake_address_ignores_missing_or_invalid_fields() {
        let cases = [
            json!({"hook": "session-start"}),
            json!({"aigit_wake": null}),
            json!({"aigit_wake": "127.0.0.1:1234"}),
            json!({"aigit_wake": {"port": 0, "token": "abc"}}),
            json!({"aigit_wake": {"port": 70000, "token": "abc"}}),
            json!({"aigit_wake": {"port": -1, "token": "abc"}}),
            json!({"aigit_wake": {"port": "1234", "token": "abc"}}),
            json!({"aigit_wake": {"port": 1234, "token": ""}}),
            json!({"aigit_wake": {"port": 1234}}),
            json!({"aigit_wake": {"token": "abc"}}),
        ];
        for raw in cases {
            let ev = event_with_raw(raw.clone());
            assert_eq!(
                Dsh.wake_address(&ev),
                None,
                "expected None for payload: {raw}"
            );
        }
    }

    #[test]
    fn parse_address_rejects_bad_inputs() {
        assert!(parse_address("not json").is_err());
        assert!(parse_address(r#"{"port":0,"token":"abc"}"#).is_err());
        assert!(parse_address(r#"{"port":1234,"token":""}"#).is_err());
        assert!(parse_address(r#"{"port":1234}"#).is_err());
    }

    #[test]
    fn wake_without_address_returns_expected_reason() {
        assert_eq!(
            wake("session-1", None, "hello").unwrap_err(),
            NO_ADDRESS_WHY
        );
        assert_eq!(
            wake("session-1", Some("   "), "hello").unwrap_err(),
            NO_ADDRESS_WHY
        );
    }
}
