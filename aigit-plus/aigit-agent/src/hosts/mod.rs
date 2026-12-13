//! Select a native adapter and emit tool matchers for bundled hooks.

pub mod agy;
pub mod codex;
pub mod dsh;
mod lineage;
#[cfg(test)]
mod tests;
mod util;

use crate::contract::{Host, HostWakeAdapter, WakeAdapter};
use aigit_host_claude::Claude;
use aigit_host_kit::Bundled;
use serde_json::{Value, json};

fn native(id: Bundled) -> Box<dyn Host> {
    match id {
        Bundled::Claude => Box::new(Claude),
        Bundled::Codex => Box::new(codex::Codex),
        Bundled::Agy => Box::new(agy::Agy),
        Bundled::Dsh => Box::new(dsh::Dsh),
    }
}

pub fn all() -> impl Iterator<Item = Box<dyn Host>> {
    Bundled::ALL.into_iter().map(native)
}

pub fn by_name(name: &str) -> Option<Box<dyn Host>> {
    Bundled::named(name).map(native)
}

/// Resolve a built-in host's reverse-wake adapter by name.
pub fn wake_adapter(name: &str) -> Option<Box<dyn WakeAdapter>> {
    by_name(name).map(|host| Box::new(HostWakeAdapter(host)) as Box<dyn WakeAdapter>)
}

/// Derived host-bundle `BeforeTool` matchers emitted from each host's single
/// Rust [`crate::contract::ToolHoldSpec`].
pub struct EmittedMatchers {
    pub agy_hooks_matcher: String,
    pub dsh_foreground_ts: String,
    pub dsh_background_ts: String,
    pub dsh_background_bool_keys_ts: String,
    pub dsh_whole_file_write_ts: String,
}

fn ts_string_array(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    format!("[{}]", inner.join(", "))
}

fn ts_string_set(const_name: &str, items: &[&str]) -> String {
    if items.is_empty() {
        format!("const {const_name} = new Set<string>([])")
    } else {
        format!("const {const_name} = new Set({})", ts_string_array(items))
    }
}

pub fn emit_matchers() -> EmittedMatchers {
    let agy_spec = agy::Agy.before_tool_spec();
    let mut agy_tools: Vec<&str> = Vec::new();
    for &t in agy_spec
        .foreground_tools
        .iter()
        .chain(agy_spec.background_tools.iter())
        .chain(agy_spec.whole_file_write_tools.iter())
    {
        if !agy_tools.contains(&t) {
            agy_tools.push(t);
        }
    }
    let dsh_spec = dsh::Dsh.before_tool_spec();
    EmittedMatchers {
        agy_hooks_matcher: agy_tools.join("|"),
        dsh_foreground_ts: ts_string_set("FOREGROUND_HOLD_TOOLS", dsh_spec.foreground_tools),
        dsh_background_ts: ts_string_set("BACKGROUND_HOLD_TOOLS", dsh_spec.background_tools),
        dsh_background_bool_keys_ts: format!(
            "const BACKGROUND_BOOL_KEYS = {} as const",
            ts_string_array(dsh_spec.background_bool_keys)
        ),
        dsh_whole_file_write_ts: ts_string_set(
            "WHOLE_FILE_WRITE_TOOLS",
            dsh_spec.whole_file_write_tools,
        ),
    }
}

pub fn emit_matchers_json() -> Value {
    let emitted = emit_matchers();
    let agy_spec = agy::Agy.before_tool_spec();
    let dsh_spec = dsh::Dsh.before_tool_spec();
    json!({
        "ok": true,
        "matchers": {
            "agy": {
                "hooks_json_matcher": emitted.agy_hooks_matcher,
                "foreground_tools": agy_spec.foreground_tools,
                "background_tools": agy_spec.background_tools,
                "background_bool_keys": agy_spec.background_bool_keys,
                "whole_file_write_tools": agy_spec.whole_file_write_tools,
            },
            "dsh": {
                "foreground_hold_tools_ts": emitted.dsh_foreground_ts,
                "background_hold_tools_ts": emitted.dsh_background_ts,
                "background_bool_keys_ts": emitted.dsh_background_bool_keys_ts,
                "whole_file_write_tools_ts": emitted.dsh_whole_file_write_ts,
                "foreground_tools": dsh_spec.foreground_tools,
                "background_tools": dsh_spec.background_tools,
                "background_bool_keys": dsh_spec.background_bool_keys,
                "whole_file_write_tools": dsh_spec.whole_file_write_tools,
            },
        }
    })
}

pub fn emit_matchers_text() -> String {
    let emitted = emit_matchers();
    format!(
        "# hosts/agy/hooks.json (PreToolUse matcher)\n{}\n\n# hosts/dsh/src/index.ts\n{}\n{}\n{}\n{}",
        emitted.agy_hooks_matcher,
        emitted.dsh_foreground_ts,
        emitted.dsh_background_ts,
        emitted.dsh_background_bool_keys_ts,
        emitted.dsh_whole_file_write_ts,
    )
}
