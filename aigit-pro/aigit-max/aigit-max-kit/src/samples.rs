//! 和 TypeScript 版 `aigit-site` 对同一批消息和目录样例，见 `samples/README.md`。

use crate::MessageState;
use serde_json::{Value, json};
use std::path::Path;

fn cases() -> Value {
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/samples/cases.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn message_state_and_directory_match_the_samples() {
    let all = cases();
    for case in list(&all["valid"]) {
        let bytes = serde_json::to_vec(&case["state"]).unwrap();
        let state: MessageState = serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("parse {}: {e}", case["about"]));
        state
            .validate()
            .unwrap_or_else(|e| panic!("validate {}: {e}", case["about"]));
        let dir = state.directory();
        assert_eq!(
            json!({
                "sessions": dir.sessions,
                "turns": dir.turns,
                "errors": dir.errors,
            }),
            case["expected"],
            "{}",
            case["about"]
        );
    }
    for case in list(&all["invalid_parse"]) {
        let parsed = serde_json::from_str::<MessageState>(text(&case["raw"]));
        assert!(
            parsed.is_err(),
            "expected parse error for {}",
            case["about"]
        );
    }
    for case in list(&all["invalid_validate"]) {
        let bytes = serde_json::to_vec(&case["state"]).unwrap();
        let state: MessageState = serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("parse {}: {e}", case["about"]));
        assert!(
            state.validate().is_err(),
            "expected validate error for {}",
            case["about"]
        );
    }
}
