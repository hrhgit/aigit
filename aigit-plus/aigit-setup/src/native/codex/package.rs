//! The local marketplace and the installed copy track aigit ownership via a
//! sibling digest marker so upgrades and path moves self-heal cleanly while
//! genuine user hand-edits, extra files, and symlinks remain protected.

use crate::native::setup::{
    BundleState, dir_matches_marker, inspect_bundle, remove_bundle, write_bundle,
};
use aigit_plugin_kit::{owned::parents_real, platform};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

const TEMPLATE: &str = include_str!("../../../../aigit-agent/hosts/codex/hooks/hooks.json");
const PLUGIN: &str = include_str!("../../../../aigit-agent/hosts/codex/.codex-plugin/plugin.json");
const MARKET: &str =
    include_str!("../../../../aigit-agent/hosts/codex/.agents/plugins/marketplace.json");
pub(super) const EVENTS: [&str; 11] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreModelRequest",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

pub(super) const CACHE: &str = "plugins/cache/aigit/aigit-agent";
pub(super) const SOURCE: &str = "aigit-marketplace";
pub(super) const MARKER: &str = "aigit-marketplace.aigit-managed.json";

pub(super) struct Package {
    pub(super) hooks: String,
    pub(super) version: String,
}

impl Package {
    pub(super) fn new(program: &str) -> Result<Self, String> {
        if program.contains(['\n', '\r', '\0']) {
            return Err("Codex 宿主路径不能含换行或空字节".into());
        }
        let quoted = format!("'{}'", program.replace('\'', "'\\''"));
        let mut hooks: Value = serde_json::from_str(TEMPLATE).map_err(|e| e.to_string())?;
        if !hooks["hooks"]
            .as_object()
            .is_some_and(|map| map.len() == EVENTS.len())
        {
            return Err("Codex 包须含十一个事件".into());
        }
        for event in EVENTS {
            let rules = &mut hooks["hooks"][event];
            if !rules.as_array().is_some_and(|a| a.len() == 1)
                || !rules[0]["hooks"].as_array().is_some_and(|a| a.len() == 1)
                || rules[0]["hooks"][0]["type"] != "command"
                || rules[0]["hooks"][0]["command"] != "aigit-agent-hook codex"
            {
                return Err(format!("Codex 包的 {event} 命令缺失、重复或不匹配"));
            }
            rules[0]["hooks"][0]["command"] = Value::String(format!("{quoted} codex"));
        }
        let plugin: Value = serde_json::from_str(PLUGIN).map_err(|e| e.to_string())?;
        let version = plugin["version"]
            .as_str()
            .ok_or("Codex 包缺少版本")?
            .to_owned();
        Ok(Self {
            hooks: hooks.to_string(),
            version,
        })
    }

    pub(super) fn files(&self) -> [(&'static str, &[u8]); 3] {
        [
            (".agents/plugins/marketplace.json", MARKET.as_bytes()),
            (".codex-plugin/plugin.json", PLUGIN.as_bytes()),
            ("hooks/hooks.json", self.hooks.as_bytes()),
        ]
    }

    pub(super) fn inspect_source(&self, root: &Path, marker: &Path) -> Result<BundleState, String> {
        let files = self.files();
        inspect_bundle(root, marker, &files, unmarked_codex_bundle)
    }

    pub(super) fn inspect_cache(&self, home: &Path, marker: &Path) -> Result<BundleState, String> {
        let cache = home.join(CACHE);
        if !parents_real(home, CACHE) {
            return Err(format!(
                "Codex 缓存路径含链接或异常，保留 {}",
                cache.display()
            ));
        }
        if !directory(&cache)? {
            return Ok(BundleState::Absent);
        }
        let mut entries = Vec::new();
        for entry in
            fs::read_dir(&cache).map_err(|e| format!("读取 {} 失败：{e}", cache.display()))?
        {
            let entry = entry.map_err(|e| format!("读取 {} 失败：{e}", cache.display()))?;
            let path = entry.path();
            if !directory(&path)? {
                return Ok(BundleState::Modified(format!(
                    "Codex 缓存含额外文件或链接，保留 {}",
                    path.display()
                )));
            }
            entries.push((entry.file_name().to_string_lossy().into_owned(), path));
        }
        if entries.is_empty() {
            return Ok(BundleState::Absent);
        }
        if entries.len() == 1 && entries[0].0 == self.version {
            return self.inspect_source(&entries[0].1, marker);
        }
        // Multiple or older version subdirs: allow self-upgrade/removal only if every subdir is untouched managed.
        for (_, sub) in &entries {
            if dir_matches_marker(sub, marker)? {
                continue;
            }
            match self.inspect_source(sub, marker)? {
                BundleState::Current | BundleState::Outdated => {}
                modified @ BundleState::Modified(_) => return Ok(modified),
                BundleState::Absent => {}
            }
        }
        Ok(BundleState::Outdated)
    }

    pub(super) fn write(&self, root: &Path, marker: &Path) -> Result<(), String> {
        let files = self.files();
        write_bundle(root, marker, &files)
    }

    pub(super) fn remove(&self, root: &Path, marker: &Path) -> Result<(), String> {
        match self.inspect_source(root, marker)? {
            BundleState::Absent => {
                crate::native::setup::remove_marker(marker);
                Ok(())
            }
            BundleState::Current | BundleState::Outdated => remove_bundle(root, marker),
            BundleState::Modified(why) => Err(why),
        }
    }
}

fn unmarked_codex_bundle(actual: &BTreeMap<String, Vec<u8>>) -> bool {
    let market_ok = actual
        .get(".agents/plugins/marketplace.json")
        .is_some_and(|b| b == MARKET.as_bytes());
    let plugin_ok = actual
        .get(".codex-plugin/plugin.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| v["name"] == "aigit-agent");
    let hooks_ok = actual
        .get("hooks/hooks.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| is_single_codex_hooks(&v));
    market_ok && plugin_ok && hooks_ok
}

fn is_single_codex_hooks(doc: &Value) -> bool {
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
                                .is_some_and(|c| c.contains("aigit-agent-codex"))
                    })
            })
        })
}

pub(super) fn directory(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(meta) if meta.file_type().is_symlink() && platform::is_system_path_alias(path) => {
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(format!("Codex 目录含链接或异常，保留 {}", path.display())),
    }
}
