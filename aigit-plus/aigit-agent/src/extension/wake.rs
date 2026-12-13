//! Reverse calls use the program observed by the original session. Registry
//! lookup is pure. Revalidation and process I/O happen outside the state lock.

use super::{
    process::{self, CallError},
    selected,
};
use crate::contract::{
    CONTRACT_VERSION, HostBinding, WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome,
};
use aigit_plugin_kit::platform;
use serde::{Deserialize, Serialize};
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

fn build_input<'a>(id: &'a str, call: &WakeCall<'a>) -> Request<'a> {
    // The external wire format deliberately contains neither the internal
    // token nor a path to the base's state directory.
    Request {
        version: CONTRACT_VERSION,
        id,
        session: call.session,
        dir: call.dir,
        address: call.address,
        text: call.text,
    }
}

fn non_empty_reason(message: String, fallback: impl FnOnce() -> String) -> String {
    if message.trim().is_empty() {
        fallback()
    } else {
        message
    }
}

fn classify(id: &str, answer: Response) -> WakeOutcome {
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
        let input = build_input(&self.id, call);
        match process::invoke_typed(&program, "wake", call.dir, &input) {
            Ok(answer) => classify(&self.id, answer),
            Err(CallError::NotStarted(why)) => WakeOutcome::Failed(why),
            Err(CallError::Started(why)) => {
                WakeOutcome::Unconfirmed(format!("未取得 {} 的唤醒回执：{why}", self.id))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse_response(id: &str, raw: Value) -> WakeOutcome {
        match process::decode(raw.to_string().as_bytes()) {
            Ok(answer) => classify(id, answer),
            Err(why) => WakeOutcome::Unconfirmed(why),
        }
    }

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
        let ok = serde_json::to_value(build_input(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
                data: Path::new("/tmp/repo/.git/aigit"),
                token: Some("secret-token"),
                address: Some("endpoint/demo"),
                text: "fix tests",
            },
        ))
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
        let err = process::encode(&build_input(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
                data: Path::new("/tmp/repo/.git/aigit"),
                token: None,
                address: None,
                text: &huge,
            },
        ))
        .unwrap_err();
        assert!(err.contains("超过"), "{err}");
    }
}
