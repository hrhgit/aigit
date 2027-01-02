//! Claude local marketplace generation, managed self-upgrade, and cache verification.

use super::config::{PLUGIN_ID, PLUGIN_NAME, read_config};
use crate::native::setup::{BundleState, inspect_bundle, write_bundle};
use aigit_plugin_kit::owned::parents_real;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

const HOOKS: &str = "hooks/hooks.json";
const TEMPLATE: &str = include_str!("../../../../aigit-agent/hosts/claude/hooks/hooks.json");
const PLUGIN: &[u8] =
    include_bytes!("../../../../aigit-agent/hosts/claude/.claude-plugin/plugin.json");
const MARKET: &[u8] =
    include_bytes!("../../../../aigit-agent/hosts/claude/.claude-plugin/marketplace.json");

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CacheState {
    Clean,
    Stale,
    Conflict(String),
}

pub(super) fn hooks(program: &str) -> Result<Value, String> {
    if program.contains(['\r', '\n', '\0']) {
        return Err("宿主路径不能含换行或空字节".into());
    }
    let quoted = format!("'{}'", program.replace('\'', "'\\''"));
    let mut package: Value = serde_json::from_str(TEMPLATE).map_err(|err| err.to_string())?;
    for (event, rules) in package["hooks"].as_object_mut().unwrap() {
        let command = &mut rules[0]["hooks"][0]["command"];
        if *command != "aigit-agent-hook claude" {
            return Err(format!("Claude 市场包中的 {event} 命令不匹配"));
        }
        *command = Value::String(format!("{quoted} claude"));
    }
    Ok(package)
}

fn bundle_files(hooks_text: &str) -> [(&'static str, &[u8]); 3] {
    [
        (".claude-plugin/plugin.json", PLUGIN),
        (".claude-plugin/marketplace.json", MARKET),
        (HOOKS, hooks_text.as_bytes()),
    ]
}

fn is_aigit_hook_command(cmd: &str) -> bool {
    cmd.contains("aigit-agent-claude") || cmd.contains("aigit-agent")
}

/// True only when every event in `hooks` has a single command invoking `aigit-agent*`.
fn is_single_aigit_hooks_doc(doc: &Value) -> bool {
    let Some(events) = doc.get("hooks").and_then(Value::as_object) else {
        return false;
    };
    !events.is_empty()
        && events.values().all(|rules| {
            rules.as_array().is_some_and(|arr| {
                arr.len() == 1
                    && arr[0]["hooks"].as_array().is_some_and(|cmds| {
                        cmds.len() == 1
                            && cmds[0]["command"]
                                .as_str()
                                .is_some_and(is_aigit_hook_command)
                    })
            })
        })
}

fn unmarked_aigit_market(actual: &BTreeMap<String, Vec<u8>>) -> bool {
    let plugin_ok = actual
        .get(".claude-plugin/plugin.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| v["name"] == PLUGIN_NAME);
    let market_ok = actual
        .get(".claude-plugin/marketplace.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| v["name"] == "aigit");
    let hooks_ok = actual
        .get(HOOKS)
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| is_single_aigit_hooks_doc(&v));
    plugin_ok && market_ok && hooks_ok
}

pub(super) fn inspect(dir: &Path, marker: &Path, expected: &Value) -> Result<BundleState, String> {
    let hooks_text = expected.to_string();
    let files = bundle_files(&hooks_text);
    inspect_bundle(dir, marker, &files, unmarked_aigit_market)
}

pub(super) fn sync(dir: &Path, marker: &Path, expected: &Value) -> Result<(), String> {
    let hooks_text = expected.to_string();
    let files = bundle_files(&hooks_text);
    write_bundle(dir, marker, &files)
}

pub(super) fn inspect_cache(config: &Path, expected: &Value) -> Result<CacheState, String> {
    let index = config.join("plugins/installed_plugins.json");
    let installed = read_config(&index);
    if !installed.is_object()
        || installed
            .get("plugins")
            .is_some_and(|plugins| !plugins.is_object())
    {
        return Err(format!("无法核实 Claude 缓存，请检查 {}", index.display()));
    }
    let mut state = CacheState::Clean;
    for id in [PLUGIN_ID, PLUGIN_NAME] {
        let Some(entries) = installed["plugins"].get(id) else {
            continue;
        };
        let entries = entries
            .as_array()
            .ok_or_else(|| format!("无法核实 {} 中的 {id}", index.display()))?;
        for entry in entries {
            match inspect_entry(entry, expected) {
                CacheState::Clean => {}
                CacheState::Stale => state = CacheState::Stale,
                conflict @ CacheState::Conflict(_) => return Ok(conflict),
            }
        }
    }
    Ok(state)
}

pub(super) fn inspect_entry(entry: &Value, expected: &Value) -> CacheState {
    let Some(dir) = entry["installPath"]
        .as_str()
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
    else {
        return CacheState::Conflict("Claude 缓存缺少绝对 installPath，请核对安装".into());
    };
    let path = dir.join(HOOKS);
    if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) || !parents_real(dir, HOOKS) {
        return CacheState::Conflict(format!(
            "Claude 缓存路径含链接或异常：{}，请核对后清理",
            path.display()
        ));
    }
    let actual = read_config(&path);
    if actual["hooks"] == expected["hooks"] {
        return CacheState::Clean;
    }
    if is_single_aigit_hooks_doc(&actual) {
        return CacheState::Stale;
    }
    CacheState::Conflict(format!(
        "Claude 缓存中的入口过期或不唯一：{}，请更新插件并重启 Claude",
        path.display()
    ))
}
