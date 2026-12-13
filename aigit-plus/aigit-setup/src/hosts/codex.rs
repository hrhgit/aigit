//! Codex CLI 宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/codex/README.md`：
//! Codex 本地市场和插件只支持安装到用户全局 `$CODEX_HOME`（默认 `~/.codex`），
//! 因此只有显式加 `--global` 才会执行安装或卸载。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::{Error, Result, platform};
use serde_json::Value;
use std::path::{Path, PathBuf};

const PLUGIN_ID: &str = "aigit-agent@aigit";
const PLUGIN_NAME: &str = "aigit-agent";
const TRUST_NOTE: &str = "Codex 插件 hook 初始为 untrusted；交互使用时请在 Codex 里运行 /hooks（或桌面端 Settings -> Hooks）审阅并信任";

fn codex_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".codex"))
}

/// 只读检查 Codex 插件状态：`$CODEX_HOME` 不存在时不调用 `codex plugin list`，
/// 避免在全新 `$HOME` 里创建 `~/.codex`。
pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    repo_root: Option<&Path>,
) -> HostInspection {
    let home = codex_home();
    let affects_global = match &home {
        Some(dir) => vec![
            dir.join("config.toml").display().to_string(),
            dir.join("plugins").display().to_string(),
        ],
        None => vec!["~/.codex/config.toml".into(), "~/.codex/plugins/".into()],
    };

    let (global_installed, global_disabled) = match &home {
        Some(dir) if dir.exists() => query_installed(&program, repo_root),
        _ => (false, false),
    };

    HostInspection {
        host: Host::Codex,
        program,
        package,
        searched_packages,
        project_installed: false,
        project_outdated: false,
        project_disabled: false,
        local_installed: false,
        global_installed,
        global_disabled,
        dsh_installed_profiles: Vec::new(),
        dsh_missing_profiles: Vec::new(),
        affects_project: Vec::new(),
        affects_global,
        note: Some(TRUST_NOTE.into()),
    }
}

fn query_installed(program: &Path, repo_root: Option<&Path>) -> (bool, bool) {
    let cwd = repo_root.unwrap_or_else(|| Path::new("."));
    let Ok(out) = run_host_cmd(program, cwd, &["plugin", "list", "--json"]) else {
        return (false, false);
    };
    if !out.success {
        return (false, false);
    }
    let Ok(val) = serde_json::from_str::<Value>(out.stdout.trim()) else {
        return (false, false);
    };
    let entries = val
        .get("installed")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    let Some(entries) = entries else {
        return (false, false);
    };
    for entry in entries {
        let id = entry["pluginId"]
            .as_str()
            .or_else(|| entry["id"].as_str())
            .unwrap_or("");
        let name = entry["name"].as_str().unwrap_or("");
        if id == PLUGIN_ID || name == PLUGIN_NAME {
            let enabled = entry["enabled"].as_bool().unwrap_or(true);
            return (enabled, !enabled);
        }
    }
    (false, false)
}

pub fn install(program: &Path, pkg_dir: &Path, cwd: &Path) -> Result<(bool, Option<String>)> {
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        std::fs::create_dir_all(Path::new(&dir))?;
    }
    let pkg = pkg_dir.to_string_lossy().into_owned();
    let mp = run_host_cmd(program, cwd, &["plugin", "marketplace", "add", &pkg])?;
    if !mp.success {
        return Err(Error::new(
            "host_install",
            format_host_failure("codex", "plugin marketplace add", &mp),
        ));
    }
    let add = run_host_cmd(program, cwd, &["plugin", "add", PLUGIN_ID, "--json"])?;
    if !add.success {
        return Err(Error::new(
            "host_install",
            format_host_failure("codex", "plugin add", &add),
        ));
    }
    Ok((true, Some(TRUST_NOTE.into())))
}

pub fn remove(program: &Path, cwd: &Path) -> Result<bool> {
    let rm = run_host_cmd(program, cwd, &["plugin", "remove", PLUGIN_ID, "--json"])?;
    if !rm.success {
        return Err(Error::new(
            "host_remove",
            format_host_failure("codex", "plugin remove", &rm),
        ));
    }
    Ok(true)
}
