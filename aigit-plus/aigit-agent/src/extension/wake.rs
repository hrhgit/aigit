//! Reverse calls use the program observed by the original session. Registry
//! lookup is pure. Revalidation and process I/O happen outside the state lock.

use super::{invoke, process, selected};
use crate::contract::{
    CONTRACT_VERSION, HostBinding, WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome,
};
use aigit_plugin_kit::platform;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

struct External {
    id: String,
    binding: HostBinding,
}

pub(crate) fn adapter(id: &str, binding: &HostBinding) -> Box<dyn WakeAdapter> {
    Box::new(External {
        id: id.into(),
        binding: binding.clone(),
    })
}

#[derive(Serialize)]
struct Request<'a> {
    version: u32,
    id: &'a str,
    session: &'a str,
    dir: &'a Path,
    address: Option<&'a str>,
    text: &'a str,
}

#[derive(Deserialize)]
struct Response {
    version: u32,
    id: String,
    outcome: String,
    message: String,
}

fn build_input(id: &str, call: &WakeCall) -> Result<Value, String> {
    // The external wire format deliberately contains neither the internal
    // token nor a path to the base's state directory.
    let request = Request {
        version: CONTRACT_VERSION,
        id,
        session: call.session,
        dir: call.dir,
        address: call.address,
        text: call.text,
    };
    let input =
        serde_json::to_value(&request).map_err(|e| format!("无法编码 {id} 的唤醒请求：{e}"))?;
    let bytes = serde_json::to_vec(&input).map_err(|e| format!("无法编码 {id} 的唤醒请求：{e}"))?;
    if bytes.len() + 1 > process::MAX_FRAME {
        return Err(format!(
            "{id} wake 请求超过 {} 字节，请拆分待办后重试",
            process::MAX_FRAME
        ));
    }
    Ok(input)
}

fn non_empty_reason(message: String, fallback: impl FnOnce() -> String) -> String {
    if message.trim().is_empty() {
        fallback()
    } else {
        message
    }
}

fn parse_response(id: &str, raw: Value) -> WakeOutcome {
    // Serde also deserializes structs from positional arrays; v1 requires a JSON object.
    if !raw.is_object() {
        return WakeOutcome::Unconfirmed(format!("未取得 {id} 的唤醒回执：回执必须是 JSON 对象"));
    }
    let answer: Response = match serde_json::from_value(raw) {
        Ok(answer) => answer,
        Err(e) => return WakeOutcome::Unconfirmed(format!("未取得 {id} 的唤醒回执：{e}")),
    };
    if answer.version != CONTRACT_VERSION || answer.id != id {
        return WakeOutcome::Unconfirmed("唤醒回执的版本或宿主名不匹配".into());
    }
    match answer.outcome.as_str() {
        "delivered" => WakeOutcome::Delivered,
        "failed" => WakeOutcome::Failed(non_empty_reason(answer.message, || {
            format!("{id} 拒绝了叫醒请求")
        })),
        "uncertain" => WakeOutcome::Unconfirmed(non_empty_reason(answer.message, || {
            format!("{id} 未确认唤醒结果")
        })),
        _ => WakeOutcome::Unconfirmed(format!("无法辨认 {id} 的唤醒结果")),
    }
}

impl WakeAdapter for External {
    fn wake_capabilities(&self) -> WakeCapabilities {
        self.binding.wake
    }

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        if let Err(why) = process::check_nested("wake") {
            return WakeOutcome::Failed(why);
        }
        let program = match selected(call.dir, &self.id) {
            Ok(path) => path,
            Err(why) => return WakeOutcome::Failed(why),
        };
        if program.as_os_str() != self.binding.program.as_os_str()
            || platform::file_stamp(&program) != Some(self.binding.stamp)
        {
            return WakeOutcome::Failed(format!(
                "{} 的宿主程序已更换。请核对登记并重新开始会话，待办已保留",
                self.id
            ));
        }
        let input = match build_input(&self.id, call) {
            Ok(input) => input,
            Err(why) => return WakeOutcome::Failed(why),
        };
        match invoke(&program, "wake", call.dir, &input) {
            Ok(raw) => parse_response(&self.id, raw),
            Err(e) => WakeOutcome::Unconfirmed(format!("未取得 {} 的唤醒回执：{e}", self.id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_response_requires_v1_object_and_classifies_outcomes() {
        assert_eq!(
            parse_response(
                "demo",
                json!({"version":1,"id":"demo","outcome":"delivered","message":"ok","extra":true})
            ),
            WakeOutcome::Delivered
        );
        assert_eq!(
            parse_response(
                "demo",
                json!({"version":1,"id":"demo","outcome":"failed","message":"busy"})
            ),
            WakeOutcome::Failed("busy".into())
        );
        match parse_response(
            "demo",
            json!({"version":1,"id":"demo","outcome":"failed","message":"   "}),
        ) {
            WakeOutcome::Failed(why) => assert!(!why.trim().is_empty()),
            other => panic!("expected Failed with fallback reason, got {other:?}"),
        }
        match parse_response(
            "demo",
            json!({"version":1,"id":"demo","outcome":"uncertain","message":""}),
        ) {
            WakeOutcome::Unconfirmed(why) => assert!(!why.trim().is_empty()),
            other => panic!("expected Unconfirmed with fallback reason, got {other:?}"),
        }

        let invalid = [
            json!([1, "demo", "delivered", "ok"]),
            json!([1, "demo", "failed", "not sent"]),
            json!(null),
            json!("delivered"),
            json!({"version":1,"id":"demo","outcome":"delivered"}),
            json!({"version":"1","id":"demo","outcome":"delivered","message":"ok"}),
            json!({"version":2,"id":"demo","outcome":"delivered","message":"ok"}),
            json!({"version":1,"id":"other","outcome":"delivered","message":"ok"}),
            json!({"version":1,"id":"demo","outcome":"ok","message":"ok"}),
        ];
        for raw in invalid {
            assert!(
                matches!(
                    parse_response("demo", raw.clone()),
                    WakeOutcome::Unconfirmed(_)
                ),
                "invalid reply must be Unconfirmed: {raw}"
            );
        }
    }

    #[test]
    fn build_input_omits_secrets_and_rejects_oversized_frame_before_spawn() {
        let ok = build_input(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
                data: Path::new("/tmp/repo/.git/aigit"),
                token: Some("secret-token"),
                address: Some("endpoint/demo"),
                text: "fix tests",
            },
        )
        .unwrap();
        assert_eq!(
            ok,
            json!({
                "version": CONTRACT_VERSION,
                "id": "demo",
                "session": "s1",
                "dir": "/tmp/wt",
                "address": "endpoint/demo",
                "text": "fix tests",
            })
        );
        assert!(ok.get("token").is_none() && ok.get("data").is_none());

        let huge = "x".repeat(process::MAX_FRAME);
        let err = build_input(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
                data: Path::new("/tmp/repo/.git/aigit"),
                token: None,
                address: None,
                text: &huge,
            },
        )
        .unwrap_err();
        assert!(err.contains("超过"), "{err}");
    }
}
