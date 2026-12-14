//! Check the address lookups advertised in the adapter's actual hook requests.

use aigit_host_agy::{Agy, ID};
use aigit_host_kit::{client, contract::Host, frame};
use serde_json::{Value, json};

fn request(hook: &str, payload: Value) -> Value {
    let event = Agy.parse_owned(Some(hook), payload).unwrap().unwrap();
    let mut response =
        &b"{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"nothing\"},\"ack\":false}\n"[..];
    let mut wire = Vec::new();
    client::exchange(&Agy, ID, &event, &mut response, &mut wire, &mut Vec::new()).unwrap();
    frame::decode(&wire).unwrap()
}

#[test]
fn mid_turn_events_without_a_usable_hint_skip_the_address_lookup() {
    for (hook, tool) in [
        ("PostToolUse", "edit_file"),
        ("PostToolUse", "read_file"),
        ("PreToolUse", "run_command"),
        ("PreInvocation", ""),
    ] {
        let mut payload = json!({"conversationId": "s"});
        if !tool.is_empty() {
            payload["toolCall"] = json!({"name":tool,"args":{}});
        }
        let frame = request(hook, payload.clone());
        assert_eq!(
            frame["wake_witness"],
            json!({"kind":"keep"}),
            "{hook} {tool}"
        );
        assert_eq!(frame["lookups"], json!([]));
        payload["artifactDirectoryPath"] = json!("");
        payload["transcriptPath"] = json!("other/transcript.jsonl");
        assert_eq!(request(hook, payload)["lookups"], json!([]));
    }
}

#[test]
fn opening_and_turn_end_still_request_port_discovery_without_a_hint() {
    for hook in ["SessionStart", "Stop"] {
        let frame = request(hook, json!({"conversationId":"s"}));
        assert_eq!(frame["wake_witness"], json!({"kind":"deferred"}));
        assert_eq!(frame["lookups"], json!(["wake_address"]));
    }
}

#[test]
fn tool_hints_preserve_the_cached_port_only_for_the_same_app_directory() {
    for key in ["artifactDirectoryPath", "transcriptPath"] {
        let payload = json!({
            "conversationId": "s", "toolCall": {"name": "edit_file"},
            (key): "app/brain/s/transcript.jsonl"
        });
        let frame = request("PostToolUse", payload.clone());
        assert_eq!(
            frame["wake_witness"],
            json!({"kind":"deferred","hint":"app"})
        );
        assert_eq!(frame["lookups"], json!(["wake_address"]));
        let event = Agy
            .parse_owned(Some("PostToolUse"), payload)
            .unwrap()
            .unwrap();
        let cached = r#"{"app_dir":"app","port":1234}"#;
        let other = r#"{"app_dir":"old","port":1234}"#;
        assert_eq!(Agy.wake_address_with_prev(&event, Some(cached)), None);
        assert_eq!(
            Agy.wake_address_with_prev(&event, None).as_deref(),
            Some("app")
        );
        assert_eq!(
            Agy.wake_address_with_prev(&event, Some(other)).as_deref(),
            Some("app")
        );
    }
}
