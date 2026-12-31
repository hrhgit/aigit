//! Read Codex's local files directly. A preview must not start Codex or create its home.

use super::PLUGIN_ID;
use super::package::{self, MARKER, Package, SOURCE};
use aigit_host_kit::setup::BundleState;
use aigit_plugin_kit::platform;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use toml_edit::{Document, Item, TableLike};

pub(super) fn home() -> Result<PathBuf, String> {
    let raw = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| platform::home_dir().map(|dir| dir.join(".codex")))
        .filter(|dir| dir.is_absolute() && dir.to_str().is_some())
        .ok_or("请为 CODEX_HOME 指定 UTF-8 绝对路径")?;
    let mut home = PathBuf::new();
    for part in raw.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !home.pop() {
                    return Err("CODEX_HOME 超出根目录，请核对路径".into());
                }
            }
            Component::Normal(name) => {
                home.push(name);
                package::directory(&home)?;
            }
            _ => home.push(part),
        }
    }
    Ok(home)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Absent,
    Package,
    Market,
    Partial,
    Outdated {
        has_market: bool,
        has_plugin_or_cache: bool,
    },
    Installed,
}

pub(super) fn inspect(
    home: &Path,
    package: &Package,
    target: &State,
) -> Result<(State, Document<String>), String> {
    let config = read_config(home)?;
    let state = inspect_state(home, package, target, config.as_item())?;
    Ok((state, config))
}

fn inspect_state(
    home: &Path,
    package: &Package,
    target: &State,
    root: &Item,
) -> Result<State, String> {
    if !package::directory(home)? {
        return Ok(State::Absent);
    }
    let source = home.join(SOURCE);
    let marker = home.join(MARKER);
    if *target == State::Installed
        && let Some(features) = table(root, "features")?
    {
        for name in ["plugins", "hooks"] {
            if let Some(value) = features.get(name)
                && value.as_bool() != Some(true)
            {
                return Err(format!(
                    "Codex 的 features.{name} 未启用，请核对 config.toml"
                ));
            }
        }
    }
    let market = table(root, "marketplaces")?.and_then(|m| m.get("aigit"));
    let plugins = table(root, "plugins")?;
    if let Some(plugins) = plugins {
        for (id, _) in plugins.iter() {
            if id != PLUGIN_ID
                && (id == "aigit-agent" || id.starts_with("aigit-agent@") || id.ends_with("@aigit"))
            {
                return Err(format!(
                    "Codex 同名插件或市场已被 {id} 使用，请核对 config.toml 中的来源"
                ));
            }
        }
    }
    let plugin = plugins.and_then(|p| p.get(PLUGIN_ID));
    if let Some(market) = market {
        let local = market.get("source_type").and_then(Item::as_str) == Some("local");
        let path = market.get("source").and_then(Item::as_str);
        // Codex stores the canonical name of macOS /var. Only accept the OS alias
        // already allowed by directory(), never a user-created symlink.
        let system_alias = source.ancestors().any(platform::is_system_path_alias)
            && source
                .canonicalize()
                .is_ok_and(|real| path == real.to_str());
        if !local || (path != source.to_str() && !system_alias) {
            return Err(format!(
                "保留同名 aigit 市场，请核对 config.toml 中的来源，预期 {}",
                source.display()
            ));
        }
    }
    if let Some(plugin) = plugin {
        if plugin.get("enabled").and_then(Item::as_bool) == Some(false) {
            return Err(format!("用户已停用 {PLUGIN_ID}，请先核对 Codex 配置"));
        }
        if plugin.get("enabled").and_then(Item::as_bool) != Some(true) {
            return Err(format!("保留自定义的 {PLUGIN_ID} 配置，请核对 config.toml"));
        }
    }
    let src_state = package.inspect_source(&source, &marker)?;
    if let BundleState::Modified(why) = src_state {
        return Err(format!(
            "Codex 入口已修改或含额外文件，保留现场（{why}），请核对来源并清理旧入口"
        ));
    }
    let cache_state = package.inspect_cache(home, &marker)?;
    if let BundleState::Modified(why) = cache_state {
        return Err(format!(
            "Codex 缓存已修改或含额外文件，保留现场（{why}），请核对来源并清理旧入口"
        ));
    }
    let has_market = market.is_some();
    let has_plugin = plugin.is_some();
    let has_cache = cache_state != BundleState::Absent;
    if src_state == BundleState::Outdated || cache_state == BundleState::Outdated {
        if src_state == BundleState::Absent && !has_market {
            return Err(format!(
                "Codex 市场、插件登记和缓存不一致，保留现场，请核对 {}",
                home.display()
            ));
        }
        return Ok(State::Outdated {
            has_market,
            has_plugin_or_cache: has_plugin || has_cache,
        });
    }
    match (
        src_state == BundleState::Current,
        has_market,
        has_plugin,
        cache_state == BundleState::Current,
    ) {
        (false, false, false, false) => Ok(State::Absent),
        (true, false, false, false) => Ok(State::Package),
        (true, true, false, false) => Ok(State::Market),
        (true, true, true, true) => Ok(State::Installed),
        (true, true, _, _) => Ok(State::Partial),
        _ => Err(format!(
            "Codex 市场、插件登记和缓存不一致，保留现场，请核对 {}",
            home.display()
        )),
    }
}

fn table<'a>(root: &'a Item, name: &str) -> Result<Option<&'a dyn TableLike>, String> {
    root.get(name)
        .map(|item| {
            item.as_table_like()
                .ok_or_else(|| format!("请核对 Codex config.toml 中的 {name} 配置"))
        })
        .transpose()
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => fs::read_to_string(path)
            .map(Some)
            .map_err(|e| format!("读取 {} 失败：{e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(format!("保留链接或异常配置，请核对 {}", path.display())),
    }
}

fn read_config(home: &Path) -> Result<Document<String>, String> {
    let path = home.join("config.toml");
    let config = Document::parse(read(&path)?.unwrap_or_default())
        .map_err(|_| format!("无法解析 {}，请检查 TOML", path.display()))?;
    if let Some(hooks) = table(config.as_item(), "hooks")?
        && hooks
            .iter()
            .any(|(key, item)| key != "state" && has_entry(item))
    {
        return Err(duplicate(&path));
    }
    let path = home.join("hooks.json");
    if let Some(text) = read(&path)? {
        let hooks: Value = serde_json::from_str(&text)
            .map_err(|_| format!("无法解析 {}，请检查 JSON", path.display()))?;
        if json_entry(&hooks) {
            return Err(duplicate(&path));
        }
    }
    Ok(config)
}

fn duplicate(path: &Path) -> String {
    format!(
        "{} 中已有 aigit 的 Codex hook，请先核对并清理旧入口或重复命令",
        path.display()
    )
}

fn is_entry(command: &str) -> bool {
    let words = command
        .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '/' | '\\'))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    words.windows(2).any(|pair| {
        matches!(
            pair,
            ["aigit-agent-codex" | "aigit-agent-codex.exe", "hook"]
        )
    }) || words
        .windows(3)
        .any(|args| matches!(args, ["aigit-agent" | "aigit-agent.exe", "hook", "codex"]))
        || words
            .windows(4)
            .any(|args| matches!(args, ["aigit" | "aigit.exe", "agent", "hook", "codex"]))
}

fn json_entry(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| {
            key == "command" && value.as_str().is_some_and(is_entry) || json_entry(value)
        }),
        Value::Array(entries) => entries.iter().any(json_entry),
        _ => false,
    }
}

fn has_entry(item: &Item) -> bool {
    if let Some(table) = item.as_table_like() {
        return table.iter().any(|(key, value)| {
            key == "command" && value.as_str().is_some_and(is_entry) || has_entry(value)
        });
    }
    if let Some(array) = item.as_array() {
        return array
            .iter()
            .any(|value| has_entry(&Item::Value(value.clone())));
    }
    if let Some(tables) = item.as_array_of_tables() {
        return tables
            .iter()
            .any(|table| has_entry(&Item::Table(table.clone())));
    }
    false
}
