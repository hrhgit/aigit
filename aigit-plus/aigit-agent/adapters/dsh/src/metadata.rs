//! TypeScript declarations for the DSH bridge, derived from its native hold table.

use super::tools::HOLD_SPEC;
use serde_json::Value;

pub(super) fn render(matchers: &mut Value) -> String {
    let mut text = String::from("# hosts/dsh/src/index.ts");
    for (field, line) in [
        (
            "foreground_hold_tools_ts",
            set("FOREGROUND_HOLD_TOOLS", HOLD_SPEC.foreground_tools),
        ),
        (
            "background_hold_tools_ts",
            set("BACKGROUND_HOLD_TOOLS", HOLD_SPEC.background_tools),
        ),
        (
            "background_bool_keys_ts",
            format!(
                "const BACKGROUND_BOOL_KEYS = {} as const",
                array(HOLD_SPEC.background_bool_keys)
            ),
        ),
        (
            "whole_file_write_tools_ts",
            set("WHOLE_FILE_WRITE_TOOLS", HOLD_SPEC.whole_file_write_tools),
        ),
    ] {
        text.push('\n');
        text.push_str(&line);
        matchers[field] = Value::String(line);
    }
    text
}

fn array(items: &[&str]) -> String {
    let quoted: Vec<_> = items.iter().map(|item| format!("'{item}'")).collect();
    format!("[{}]", quoted.join(", "))
}

fn set(name: &str, items: &[&str]) -> String {
    if items.is_empty() {
        format!("const {name} = new Set<string>([])")
    } else {
        format!("const {name} = new Set({})", array(items))
    }
}
