//! Waking an idle dsh session through the bridge's local TCP wake endpoint.
//!
//! The `hosts/dsh/` Cordis bundle listens on `127.0.0.1:<random port>` with a
//! per-process random hex token and attaches `aigit_wake: {port, token}` to
//! every hook payload. We persist that JSON string via `Host::wake_address`
//! and send one line of JSON (`{token, session, text}\n`) when the session is
//! idle.

use crate::contract::{HookEvent, WakeOutcome};
use crate::hosts::util::{LocalTcpError, is_io_timeout, send_local_tcp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};

const NO_ADDRESS_WHY: &str = "没有 dsh 叫醒入口：dsh 桥接没开入口或者版本太旧";
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;
const MAX_ERROR_SNIPPET: usize = 256;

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
pub(super) fn wake(session: &str, address: Option<&str>, text: &str) -> WakeOutcome {
    let Some(raw) = address.map(str::trim).filter(|s| !s.is_empty()) else {
        return WakeOutcome::Failed(NO_ADDRESS_WHY.to_string());
    };
    let addr = match parse_address(raw) {
        Ok(addr) => addr,
        Err(e) => return WakeOutcome::Failed(e),
    };
    send_request(&addr, session, text)
}

fn send_request(addr: &WakeAddress, session: &str, text: &str) -> WakeOutcome {
    let mut line = json!({
        "token": addr.token,
        "session": session,
        "text": text,
    })
    .to_string();
    line.push('\n');
    let stream = match send_local_tcp(addr.port, line.as_bytes()) {
        Ok(stream) => stream,
        Err(LocalTcpError::Connect(err)) => {
            return WakeOutcome::Failed(format!(
                "连不上本机 dsh 叫醒入口（端口 {}）：{err}",
                addr.port
            ));
        }
        Err(LocalTcpError::Write(err)) => {
            return WakeOutcome::Failed(format!("往 dsh 叫醒入口发请求失败：{err}"));
        }
    };

    read_response(stream)
}

fn read_response<R: Read>(stream: R) -> WakeOutcome {
    let mut reader = BufReader::new(stream).take(MAX_RESPONSE_BYTES);
    let mut line = String::new();
    let n = match reader.read_line(&mut line) {
        Ok(n) => n,
        Err(e) if is_io_timeout(&e) => {
            return WakeOutcome::Uncertain(format!("没读到 dsh 叫醒入口的回复：{e}"));
        }
        Err(e) => return WakeOutcome::Unconfirmed(format!("没读到 dsh 叫醒入口的回复：{e}")),
    };
    if n == 0 {
        return WakeOutcome::Unconfirmed("dsh 叫醒入口关闭了连接，没有返回结果".into());
    }
    if !line.ends_with('\n') {
        return WakeOutcome::Unconfirmed("dsh 叫醒入口返回的回复不完整".into());
    }
    parse_response_line(&line)
}

fn parse_response_line(line: &str) -> WakeOutcome {
    let trimmed = line.trim();
    let bad = || {
        WakeOutcome::Unconfirmed(format!(
            "看不懂 dsh 叫醒入口的回复：{}",
            &trimmed[..trimmed.floor_char_boundary(MAX_ERROR_SNIPPET)]
        ))
    };
    // Deserialize directly so that duplicate fields cannot overwrite a refusal.
    if !trimmed.starts_with('{') {
        return bad();
    }
    let Ok(resp) = serde_json::from_str::<WakeResponse>(trimmed) else {
        return bad();
    };
    if resp.ok {
        return WakeOutcome::Delivered;
    }
    match resp.why.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(why) => WakeOutcome::Failed(format!("dsh 拒绝了叫醒请求：{why}")),
        None => WakeOutcome::Failed("dsh 拒绝了叫醒请求".into()),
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
            wake("session-1", None, "hello"),
            WakeOutcome::Failed(NO_ADDRESS_WHY.into())
        );
        assert_eq!(
            wake("session-1", Some("   "), "hello"),
            WakeOutcome::Failed(NO_ADDRESS_WHY.into())
        );
    }

    struct ErrReader(std::io::ErrorKind);

    impl Read for ErrReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(self.0, "injected"))
        }
    }

    #[test]
    fn read_response_classifies_io_errors_framing_and_json_strictly() {
        assert_eq!(
            read_response(&b"{\"ok\":true}\n"[..]),
            WakeOutcome::Delivered
        );
        assert_eq!(
            read_response(&b"{\"ok\":false,\"why\":\"busy\"}\n"[..]),
            WakeOutcome::Failed("dsh 拒绝了叫醒请求：busy".into())
        );
        assert_eq!(
            read_response(&b"{\"ok\":false}\n"[..]),
            WakeOutcome::Failed("dsh 拒绝了叫醒请求".into())
        );
        assert!(matches!(
            read_response(ErrReader(std::io::ErrorKind::TimedOut)),
            WakeOutcome::Uncertain(_)
        ));
        assert!(matches!(
            read_response(ErrReader(std::io::ErrorKind::WouldBlock)),
            WakeOutcome::Uncertain(_)
        ));
        assert!(matches!(
            read_response(ErrReader(std::io::ErrorKind::ConnectionReset)),
            WakeOutcome::Unconfirmed(_)
        ));
        let oversized = vec![b'x'; MAX_RESPONSE_BYTES as usize + 16];
        for raw in [
            &b""[..],
            &b"{\"ok\":true}"[..],
            &b"{\"ok\":false,\"why\":\"busy\"}"[..],
            &b"{\"ok\":false,\"ok\":true}\n"[..],
            &b"{\"ok\":true,\"ok\":false}\n"[..],
            &b"[true,null]\n"[..],
            &b"[false,\"busy\"]\n"[..],
            &b"{\"ok\":true} {}\n"[..],
            &b"\xff\xfe\n"[..],
            &oversized[..],
        ] {
            assert!(
                matches!(read_response(raw), WakeOutcome::Unconfirmed(_)),
                "expected Unconfirmed for {:?}",
                &raw[..raw.len().min(64)]
            );
        }
    }
}
