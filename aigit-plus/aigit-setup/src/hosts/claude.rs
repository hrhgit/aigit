use crate::platform;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const PLUGIN_NAME: &str = "aigit-agent";
pub const PLUGIN_ID: &str = "aigit-agent@aigit";
/// 项目级配置（相对工作目录根）。
pub const PROJECT_SETTINGS: &str = ".claude/settings.json";

/// 配置里只有 `aigit-agent` 自己的内容：顶层只有 `$schema`、`enabledPlugins`（只含本插件）、
/// `extraKnownMarketplaces`（只含市场 `aigit`）。只用来核对“本次安装从零写出的文件确实是插件的样子”，
/// 不能单凭它认领：用户手写的同样内容也满足它（见 `crate::owned`）。
fn settings_only_plugin(bytes: &[u8], package: Option<&Path>) -> bool {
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

pub fn claude_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".claude"))
}

pub fn read_config(path: &Path) -> Value {
    // 不存在允许初装。已有但读不懂的配置不能按空白配置处理。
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
            .is_some_and(|hooks| hooks.to_string().contains("aigit-agent"))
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

/// 配置字节没变时，别的作用域仍可能把同名市场指向别处。
/// 只查文件，不在核对清单和预演时启动 Claude。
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

/// Source proof used by the generic generated-file manifest checker.
/// The checker passes the package-less form because this proof is also used
/// after installation, when the adapter's current market is the authority.
pub fn source_matches(root: &Path, _rel: &str, bytes: &[u8]) -> bool {
    let package = claude_config_dir().map(|dir| dir.join("aigit-marketplace"));
    can_claim(root, package.as_deref(), bytes)
}

/// 市场名相同不能说明是同一份包。只认能解析到本次宿主包目录的本地来源。
/// `installPath` 可能是宿主自己的缓存目录，不能拿来判断市场来源。
fn other_market(markets: &Value, package: Option<&Path>) -> bool {
    let Some(market) = markets.get("aigit") else {
        return !markets.is_object();
    };
    let source = &market["source"];
    let path = source["path"].as_str().map(Path::new);
    !(source["source"] == "directory"
        && path
            .zip(package)
            .is_some_and(|(p, pkg)| p.is_absolute() && platform::same_path(p, pkg)))
}

pub fn enabled(data: &Value) -> Option<bool> {
    let enabled = data["enabledPlugins"].as_object()?;
    enabled
        .get(PLUGIN_ID)
        .or_else(|| enabled.get(PLUGIN_NAME))?
        .as_bool()
}

pub fn market_dir() -> Option<PathBuf> {
    claude_config_dir().map(|dir| dir.join("aigit-marketplace"))
}
