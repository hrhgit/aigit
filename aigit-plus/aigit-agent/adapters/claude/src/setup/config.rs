//! Claude Code config paths, scope inspection, and foreign-market protection.

use aigit_plugin_kit::platform;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const PLUGIN_NAME: &str = "aigit-agent";
pub const PLUGIN_ID: &str = "aigit-agent@aigit";
pub const PROJECT_SETTINGS: &str = ".claude/settings.json";

pub fn claude_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".claude"))
}

pub fn market_dir() -> Option<PathBuf> {
    claude_config_dir().map(|dir| dir.join("aigit-marketplace"))
}

pub fn market_marker() -> Option<PathBuf> {
    claude_config_dir().map(|dir| dir.join("aigit-marketplace.aigit-managed.json"))
}

pub fn read_config(path: &Path) -> Value {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Value::Object(Default::default());
        }
        Ok(meta) if meta.is_file() => {}
        _ => return Value::Null,
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn preserve_config(settings: &Value, package: Option<&Path>) -> bool {
    !settings.is_object()
        || settings.get("enabledPlugins").is_some_and(|plugins| {
            !plugins.is_object()
                || [PLUGIN_ID, PLUGIN_NAME]
                    .iter()
                    .any(|id| plugins.get(*id).is_some_and(|value| !value.is_boolean()))
        })
        || settings
            .get("hooks")
            .is_some_and(|hooks| value_mentions(hooks, PLUGIN_NAME))
        || settings
            .get("extraKnownMarketplaces")
            .is_some_and(|markets| other_market(markets, package))
}

pub fn preserve_user_market(dir: Option<&Path>, user: &Value, package: Option<&Path>) -> bool {
    dir.is_some_and(|d| {
        other_market(
            &read_config(&d.join("plugins/known_marketplaces.json")),
            package,
        ) || preserve_config(user, package)
    })
}

pub fn settings_only_plugin(bytes: &[u8], package: Option<&Path>) -> bool {
    let Ok(settings) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if preserve_config(&settings, package) || enabled(&settings) != Some(true) {
        return false;
    }
    settings.as_object().is_some_and(|map| {
        map.iter().all(|(k, v)| match k.as_str() {
            "$schema" => v.is_string(),
            "enabledPlugins" => v.as_object().is_some_and(|m| m.len() == 1),
            "extraKnownMarketplaces" => v
                .as_object()
                .is_some_and(|m| m.keys().all(|name| name == "aigit")),
            _ => false,
        })
    })
}

pub fn can_claim(root: &Path, package: Option<&Path>, bytes: &[u8]) -> bool {
    let dir = claude_config_dir();
    let user = dir
        .as_ref()
        .map(|p| read_config(&p.join("settings.json")))
        .unwrap_or_default();
    settings_only_plugin(bytes, package)
        && !preserve_config(
            &read_config(&root.join(".claude/settings.local.json")),
            package,
        )
        && !preserve_user_market(dir.as_deref(), &user, package)
}

fn value_mentions(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(s) => s.contains(needle),
        Value::Array(items) => items.iter().any(|item| value_mentions(item, needle)),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| k.contains(needle) || value_mentions(v, needle)),
        _ => false,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn other_market(markets: &Value, package: Option<&Path>) -> bool {
    let Some(market) = markets.get("aigit") else {
        return !markets.is_object();
    };
    let source = &market["source"];
    let path = source["path"].as_str().map(Path::new);
    !(source["source"] == "directory"
        && path
            .zip(package)
            .is_some_and(|(p, pkg)| p.is_absolute() && same_path(p, pkg)))
}

pub fn enabled(data: &Value) -> Option<bool> {
    let enabled = data["enabledPlugins"].as_object()?;
    enabled
        .get(PLUGIN_ID)
        .or_else(|| enabled.get(PLUGIN_NAME))?
        .as_bool()
}
