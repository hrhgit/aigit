use aigit_plugin_kit::git::Git;
use std::path::{Path, PathBuf};

const CONFIG_KEY: &str = "aigit-setup.dshProfiles";
const DEFAULT_PROFILES: [&str; 2] = ["headless", "web"];

pub(super) fn configured(cwd: &Path) -> Result<Vec<String>, String> {
    let git = Git::discover(cwd, false).map_err(|error| error.message)?;
    // This is a single Git value. A repository can override the global list.
    let configured = git.config(CONFIG_KEY).map_err(|error| error.message)?;
    let mut names: Vec<String> = configured
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        names.extend(DEFAULT_PROFILES.map(str::to_owned));
    }
    for name in &names {
        if name.eq_ignore_ascii_case("desktop") {
            return Err(
                "DSH desktop profile 由桌面应用管理，请核对 aigit-setup.dshProfiles".into(),
            );
        }
        if name.eq_ignore_ascii_case("node_modules")
            || name.len() > 64
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(format!("DSH profile 名称无效：{name:?}"));
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

pub(super) fn dsh_home() -> Result<PathBuf, String> {
    let home = if let Some(path) = std::env::var_os("DSH_HOME").filter(|value| !value.is_empty()) {
        PathBuf::from(path)
    } else {
        aigit_plugin_kit::platform::home_dir()
            .map(|home| home.join(".dsh"))
            .ok_or("无法确定 DSH_HOME 或用户主目录")?
    };
    if !home.is_absolute()
        || home.to_str().is_none()
        || home
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(format!(
            "DSH_HOME 必须是无 .. 的 UTF-8 绝对路径：{}",
            home.display()
        ));
    }
    Ok(home)
}
