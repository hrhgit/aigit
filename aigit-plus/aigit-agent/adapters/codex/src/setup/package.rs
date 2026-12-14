//! The local marketplace and the installed copy must contain exactly the same
//! three files. Codex removes the entire plugin cache, including older versions.

use aigit_plugin_kit::{fsutil, owned::parents_real};
use serde_json::Value;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const TEMPLATE: &str = include_str!("../../../../hosts/codex/hooks/hooks.json");
const PLUGIN: &str = include_str!("../../../../hosts/codex/.codex-plugin/plugin.json");
const MARKET: &str = include_str!("../../../../hosts/codex/.agents/plugins/marketplace.json");
const EVENTS: [&str; 8] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "SubagentStop",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

pub(super) const CACHE: &str = "plugins/cache/aigit/aigit-agent";
pub(super) const SOURCE: &str = "aigit-marketplace";

pub(super) struct Package {
    hooks: String,
    version: String,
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
            return Err("Codex 包须含八个事件".into());
        }
        for event in EVENTS {
            let rules = &mut hooks["hooks"][event];
            if !rules.as_array().is_some_and(|a| a.len() == 1)
                || !rules[0]["hooks"].as_array().is_some_and(|a| a.len() == 1)
                || rules[0]["hooks"][0]["type"] != "command"
                || rules[0]["hooks"][0]["command"] != format!("aigit-agent-codex hook {event}")
            {
                return Err(format!("Codex 包的 {event} 命令缺失、重复或不匹配"));
            }
            rules[0]["hooks"][0]["command"] = Value::String(format!("{quoted} hook {event}"));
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

    fn files(&self) -> [(&'static str, &str); 3] {
        [
            (".agents/plugins/marketplace.json", MARKET),
            (".codex-plugin/plugin.json", PLUGIN),
            ("hooks/hooks.json", &self.hooks),
        ]
    }

    pub(super) fn verify(&self, root: &Path) -> Result<bool, String> {
        if !directory(root)? {
            return Ok(false);
        }
        only(root, &[".agents", ".codex-plugin", "hooks"])?;
        only(&root.join(".agents"), &["plugins"])?;
        for (rel, expected) in self.files() {
            let file = root.join(rel);
            let name = rel.rsplit('/').next().unwrap();
            only(file.parent().unwrap(), &[name])?;
            if !file.symlink_metadata().is_ok_and(|m| m.is_file())
                || !fs::read(&file).is_ok_and(|bytes| bytes == expected.as_bytes())
            {
                return Err(format!(
                    "Codex 入口过期、登记路径不符或文件已修改，保留 {}，请核对来源并清理旧入口",
                    file.display()
                ));
            }
        }
        Ok(true)
    }

    pub(super) fn cached(&self, home: &Path) -> Result<bool, String> {
        let cache = home.join(CACHE);
        if !parents_real(home, CACHE) {
            return Err(format!(
                "Codex 缓存路径含链接或异常，保留 {}",
                cache.display()
            ));
        }
        if !directory(&cache)? {
            return Ok(false);
        }
        only(&cache, &[&self.version])?;
        self.verify(&cache.join(&self.version))
    }

    // Publish only a complete package, so interruption before registration can be retried.
    pub(super) fn create(&self, root: &Path) -> Result<(), String> {
        let tmp = fsutil::temp_path(root);
        let write = || -> io::Result<()> {
            fs::create_dir(&tmp)?;
            for (rel, contents) in self.files() {
                let path = tmp.join(rel);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::File::create_new(path)?.write_all(contents.as_bytes())?;
            }
            fs::rename(&tmp, root)
        };
        write().map_err(|e| format!("创建 Codex 市场 {} 失败：{e}", root.display()))
    }

    pub(super) fn remove(&self, root: &Path) -> Result<(), String> {
        if !self.verify(root)? {
            return Ok(());
        }
        // Detach first. Only unlink known files, never recursively delete a user's tree.
        let tmp = fsutil::temp_path(root);
        let remove = || -> io::Result<()> {
            fs::rename(root, &tmp)?;
            for (rel, _) in self.files() {
                fs::remove_file(tmp.join(rel))?;
            }
            for dir in [".agents/plugins", ".agents", ".codex-plugin", "hooks"] {
                fs::remove_dir(tmp.join(dir))?;
            }
            fs::remove_dir(&tmp)
        };
        remove().map_err(|e| format!("清理 Codex 市场失败，请核对 {}：{e}", tmp.display()))
    }
}

pub(super) fn directory(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(format!("Codex 目录含链接或异常，保留 {}", path.display())),
    }
}

fn only(dir: &Path, names: &[&str]) -> Result<(), String> {
    let problem = || {
        format!(
            "Codex 市场或缓存含旧版、链接或额外文件，请核对 {}",
            dir.display()
        )
    };
    if !directory(dir)? {
        return Err(problem());
    }
    let mut count = 0;
    for entry in fs::read_dir(dir).map_err(|_| problem())? {
        let entry = entry.map_err(|_| problem())?;
        if !names.iter().any(|name| entry.file_name() == *name) {
            return Err(problem());
        }
        count += 1;
    }
    if count != names.len() {
        return Err(problem());
    }
    Ok(())
}
