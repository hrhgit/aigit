use aigit_plugin_kit::owned::parents_real;
use aigit_setup::hosts::claude::{PLUGIN_ID, PLUGIN_NAME, read_config};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::Path;

const HOOKS: &str = "hooks/hooks.json";
const TEMPLATE: &str = include_str!("../../../../hosts/claude/hooks/hooks.json");
const PLUGIN: &[u8] = include_bytes!("../../../../hosts/claude/.claude-plugin/plugin.json");
const MARKET: &[u8] = include_bytes!("../../../../hosts/claude/.claude-plugin/marketplace.json");

pub(super) fn hooks(program: &str) -> Result<Value, String> {
    if program.contains(['\r', '\n', '\0']) {
        return Err("宿主路径不能含换行或空字节".into());
    }
    let quoted = format!("'{}'", program.replace('\'', "'\\''"));
    let mut package: Value = serde_json::from_str(TEMPLATE).map_err(|err| err.to_string())?;
    for (event, rules) in package["hooks"].as_object_mut().unwrap() {
        let command = &mut rules[0]["hooks"][0]["command"];
        if *command != format!("aigit-agent-claude hook {event}") {
            return Err(format!("Claude 市场包中的 {event} 命令不匹配"));
        }
        *command = Value::String(format!("{quoted} hook {event}"));
    }
    Ok(package)
}

pub(super) fn ensure(dir: &Path, expected: &Value, write: bool) -> Result<bool, String> {
    let hooks = expected.to_string();
    let files = [
        (".claude-plugin/plugin.json", PLUGIN),
        (".claude-plugin/marketplace.json", MARKET),
        (HOOKS, hooks.as_bytes()),
    ];
    let create = match dir.symlink_metadata() {
        Ok(meta) if meta.is_dir() => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        _ => return Err(format!("保留来源不明的市场路径 {}", dir.display())),
    };
    if create && !write {
        return Ok(false);
    }
    if create {
        fs::create_dir(dir).map_err(|err| format!("创建 {} 失败：{err}", dir.display()))?;
        for name in [".claude-plugin", "hooks"] {
            fs::create_dir(dir.join(name)).map_err(|err| err.to_string())?;
        }
    }
    if !create {
        for (parent, names) in [
            ("", &[".claude-plugin", "hooks"][..]),
            (".claude-plugin", &["marketplace.json", "plugin.json"]),
            ("hooks", &["hooks.json"]),
        ] {
            let folder = dir.join(parent);
            if !folder.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                return Err(format!("市场目录异常，保留 {}", folder.display()));
            }
            for entry in fs::read_dir(&folder).map_err(|err| err.to_string())? {
                let path = entry.map_err(|err| err.to_string())?.path();
                if !names.iter().any(|name| path == folder.join(name)) {
                    return Err(format!("市场含额外文件，保留 {}", path.display()));
                }
            }
        }
    }
    for (rel, bytes) in files {
        let path = dir.join(rel);
        if !parents_real(dir, rel) {
            return Err(format!("市场目录含链接，保留 {}", path.display()));
        }
        if create {
            fs::File::create_new(&path)
                .and_then(|mut file| file.write_all(bytes))
                .map_err(|err| format!("写入 {} 失败：{err}", path.display()))?;
        } else if !path.symlink_metadata().is_ok_and(|meta| meta.is_file())
            || !fs::read(&path).is_ok_and(|content| content == bytes)
        {
            return Err(format!(
                "市场入口过期或已修改，保留 {}，请核对登记、更新插件并重启 Claude",
                path.display()
            ));
        }
    }
    Ok(true)
}

pub(super) fn verify_cache(config: &Path, expected: &Value) -> Result<(), String> {
    let index = config.join("plugins/installed_plugins.json");
    let installed = read_config(&index);
    if !installed.is_object()
        || installed
            .get("plugins")
            .is_some_and(|plugins| !plugins.is_object())
    {
        return Err(format!("无法核实 Claude 缓存，请检查 {}", index.display()));
    }
    for id in [PLUGIN_ID, PLUGIN_NAME] {
        let Some(entries) = installed["plugins"].get(id) else {
            continue;
        };
        let entries = entries
            .as_array()
            .ok_or_else(|| format!("无法核实 {} 中的 {id}", index.display()))?;
        for entry in entries {
            verify_entry(entry, expected)?;
        }
    }
    Ok(())
}

pub(super) fn verify_entry(entry: &Value, expected: &Value) -> Result<(), String> {
    let dir = entry["installPath"]
        .as_str()
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .ok_or("Claude 缓存缺少绝对 installPath，请核对安装")?;
    let path = dir.join(HOOKS);
    if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        || !parents_real(dir, HOOKS)
        || read_config(&path)["hooks"] != expected["hooks"]
    {
        return Err(format!(
            "Claude 缓存中的入口过期或不唯一：{}，请更新插件并重启 Claude",
            path.display()
        ));
    }
    Ok(())
}
