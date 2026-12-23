//! Reverse calls use the program observed by the original session. Registry
//! lookup is pure. Revalidation and process I/O happen outside the state lock.

use super::{
    process::{self, CallError},
    selected_cached,
};
use crate::contract::{
    CONTRACT_VERSION, HostBinding, WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome,
};
use aigit_host_kit::wire::{WakeRequest, WakeResponse};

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

fn non_empty_reason(message: String, fallback: impl FnOnce() -> String) -> String {
    if message.trim().is_empty() {
        fallback()
    } else {
        message
    }
}

fn classify(id: &str, answer: WakeResponse) -> WakeOutcome {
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
        if self.binding.version != CONTRACT_VERSION {
            return WakeOutcome::Failed(format!(
                "{} 的会话绑定协议版本 {} 不受支持，请重新开始会话",
                self.id, self.binding.version
            ));
        }
        deliver(&self.id, "wake", call)
    }
}

/// Forward an explicit session address through the locally selected adapter.
pub fn queue(input: impl std::io::Read) -> serde_json::Value {
    use serde_json::json;
    #[derive(serde::Deserialize)]
    struct Request {
        version: u32,
        id: String,
        session: String,
        text: String,
    }
    let Ok(request) = serde_json::from_reader::<_, Request>(input) else {
        return json!({"ok":false,"error":"protocol","message":"会话消息格式无效"});
    };
    if request.version != CONTRACT_VERSION || request.session.is_empty() || request.text.is_empty()
    {
        return json!({"ok":false,"error":"protocol","message":"需要有效的版本、会话号和正文"});
    }
    let Ok(dir) = std::env::current_dir() else {
        return json!({"ok":false,"error":"io","message":"无法取得当前目录"});
    };
    let call = WakeCall {
        session: &request.session,
        dir: &dir,
        address: None,
        text: &request.text,
    };
    match deliver(&request.id, "queue", &call) {
        WakeOutcome::Delivered => json!({"ok": true,"queued":true}),
        WakeOutcome::Failed(why) => json!({"ok":false,"error":"queue_failed","message":why}),
        WakeOutcome::Unconfirmed(why) => json!({"ok":false,"error":"uncertain","message":why}),
    }
}

fn deliver(id: &str, op: &str, call: &WakeCall) -> WakeOutcome {
    let program = match selected_cached(call.dir, id) {
        Ok(path) => path,
        Err(why) => return WakeOutcome::Failed(why),
    };
    let input = WakeRequest::new(id, call);
    match process::invoke_typed(&program, op, call.dir, &input) {
        Ok(answer) => classify(id, answer),
        Err(CallError::NotSent(why)) => WakeOutcome::Failed(why),
        Err(CallError::Started(why)) => {
            WakeOutcome::Unconfirmed(format!("未取得 {id} 的 {op} 回执：{why}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_host_kit::frame;
    use serde_json::{Value, json};
    use std::path::Path;

    fn parse_response(id: &str, raw: Value) -> WakeOutcome {
        match frame::decode(raw.to_string().as_bytes()) {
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
        let ok = serde_json::to_value(WakeRequest::new(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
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

        let huge = "x".repeat(frame::MAX_FRAME);
        let err = frame::encode(&WakeRequest::new(
            "demo",
            &WakeCall {
                session: "s1",
                dir: Path::new("/tmp/wt"),
                address: None,
                text: &huge,
            },
        ))
        .unwrap_err();
        assert!(err.contains("超过"), "{err}");
    }
}
