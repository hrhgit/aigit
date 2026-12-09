//! Claude Code 宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/claude/README.md`：
//! - 默认（项目级）：`claude plugin install aigit-agent --marketplace <pkg> --scope project`
//!   写入 `<repo>/.claude/settings.json`（Claude CLI 同时会在 `~/.claude/plugins/known_marketplaces.json` 登记本地市场）。
//! - 全局（`--global`）：`claude plugin install aigit-agent --marketplace <pkg> --scope user`
//!   写入 `~/.claude/settings.json`。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::{Error, Result, platform};
use serde_json::Value;
use std::path::{Path, PathBuf};

const PLUGIN_NAME: &str = "aigit-agent";
const PLUGIN_ID: &str = "aigit-agent@aigit";

#[derive(Default)]
struct ClaudeStatus {
    project_installed: bool,
    project_outdated: bool,
    local_installed: bool,
    global_installed: bool,
    global_disabled: bool,
    global_outdated: bool,
}

fn claude_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".claude"))
}

/// 只读检查 Claude Code 插件状态：当仓库 `.claude` 和 `~/.claude` 都不存在时不调 `claude plugin list`，
/// 避免在全新 `$HOME` 里提前生成 `~/.claude` 目录。
pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    repo_root: Option<&Path>,
) -> HostInspection {
    let config_dir = claude_config_dir();
    let project_claude = repo_root.map(|r| r.join(".claude"));
    let mut affects_project = Vec::new();
    if let Some(root) = repo_root {
        affects_project.push(root.join(".claude/settings.json").display().to_string());
    } else {
        affects_project.push(".claude/settings.json".into());
    }
    let mut affects_global = Vec::new();
    if let Some(dir) = &config_dir {
        let mp = dir
            .join("plugins/known_marketplaces.json")
            .display()
            .to_string();
        affects_project.push(mp.clone());
        affects_global.push(dir.join("settings.json").display().to_string());
        affects_global.push(mp);
    } else {
        affects_global.push("~/.claude/settings.json".into());
    }

    let should_query = project_claude.as_ref().is_some_and(|p| p.exists())
        || config_dir.as_ref().is_some_and(|p| p.exists());

    let status = if should_query {
        query_installed(&program, repo_root, config_dir.as_deref())
    } else {
        ClaudeStatus::default()
    };

    HostInspection {
        host: Host::Claude,
        program,
        package,
        searched_packages,
        project_installed: status.project_installed,
        project_outdated: status.project_outdated,
        local_installed: status.local_installed,
        global_installed: status.global_installed,
        global_disabled: status.global_disabled,
        global_outdated: status.global_outdated,
        dsh_installed_profiles: Vec::new(),
        dsh_missing_profiles: Vec::new(),
        affects_project,
        affects_global,
        note: None,
    }
}

fn query_installed(
    program: &Path,
    repo_root: Option<&Path>,
    config_dir: Option<&Path>,
) -> ClaudeStatus {
    let cwd = repo_root.unwrap_or_else(|| Path::new("."));
    if let Some(entries) = query_list_entries(program, cwd) {
        return parse_claude_list(&entries, repo_root);
    }
    // 退回到直接读 settings.json 的 enabledPlugins。
    let (proj_cur, proj_leg) = repo_root
        .map(|r| settings_enabled_pair(&r.join(".claude/settings.json")))
        .unwrap_or((false, false));
    let (local_cur, local_leg) = repo_root
        .map(|r| settings_enabled_pair(&r.join(".claude/settings.local.json")))
        .unwrap_or((false, false));
    let (global_cur, global_leg) = config_dir
        .map(|d| settings_enabled_pair(&d.join("settings.json")))
        .unwrap_or((false, false));
    ClaudeStatus {
        project_installed: proj_cur || proj_leg,
        project_outdated: proj_leg,
        local_installed: local_cur || local_leg,
        global_installed: global_cur || global_leg,
        global_disabled: false,
        global_outdated: global_leg,
    }
}

fn query_list_entries(program: &Path, cwd: &Path) -> Option<Vec<Value>> {
    let out = run_host_cmd(program, cwd, &["plugin", "list", "--json"]).ok()?;
    if !out.success {
        return None;
    }
    let val = serde_json::from_str::<Value>(out.stdout.trim()).ok()?;
    extract_entries(&val).cloned()
}

fn extract_entries(val: &Value) -> Option<&Vec<Value>> {
    val.as_array()
        .or_else(|| val.get("plugins").and_then(Value::as_array))
        .or_else(|| val.get("installed").and_then(Value::as_array))
}

fn parse_claude_list(entries: &[Value], repo_root: Option<&Path>) -> ClaudeStatus {
    let mut project_cur = false;
    let mut project_leg = false;
    let mut local_cur = false;
    let mut local_leg = false;
    let mut global_cur = false;
    let mut global_leg = false;
    let mut global_disabled = false;
    for entry in entries {
        let id = entry_id(entry);
        let is_cur = id == PLUGIN_ID || id == PLUGIN_NAME;
        let is_leg = legacy::is_legacy_id(id);
        if !is_cur && !is_leg {
            continue;
        }
        let enabled = entry["enabled"].as_bool().unwrap_or(true);
        let scope = entry["scope"].as_str().unwrap_or("user");
        let has_project_settings = repo_root.is_none_or(|root| {
            let path = root.join(".claude/settings.json");
            let (cur, leg) = settings_enabled_pair(&path);
            if is_cur { cur } else { leg }
        });
        let path_matches = match (entry["projectPath"].as_str(), repo_root) {
            (Some(p), Some(root)) => platform::same_path(Path::new(p), root),
            (None, Some(_)) => has_project_settings,
            _ => true,
        };
        match scope {
            "project" if path_matches && has_project_settings && enabled => {
                if is_cur {
                    project_cur = true;
                } else {
                    project_leg = true;
                }
            }
            "local" if path_matches && enabled => {
                if is_cur {
                    local_cur = true;
                } else {
                    local_leg = true;
                }
            }
            "user" => {
                if enabled {
                    if is_cur {
                        global_cur = true;
                    } else {
                        global_leg = true;
                    }
                } else {
                    global_disabled = true;
                }
            }
            _ => {}
        }
    }
    ClaudeStatus {
        project_installed: project_cur || project_leg,
        project_outdated: project_leg,
        local_installed: local_cur || local_leg,
        global_installed: global_cur || global_leg,
        global_disabled: global_disabled && !global_cur,
        global_outdated: global_leg,
    }
}

fn entry_id(entry: &Value) -> &str {
    entry["id"]
        .as_str()
        .or_else(|| entry["pluginId"].as_str())
        .or_else(|| entry["name"].as_str())
        .unwrap_or("")
}

fn settings_enabled_pair(path: &Path) -> (bool, bool) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return (false, false);
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return (false, false);
    };
    let Some(map) = val["enabledPlugins"].as_object() else {
        return (false, false);
    };
    let cur = map
        .iter()
        .any(|(k, v)| (k == PLUGIN_ID || k == PLUGIN_NAME) && v == true);
    let leg = map
        .iter()
        .any(|(k, v)| legacy::is_legacy_id(k) && v == true);
    (cur, leg)
}

pub fn install(
    program: &Path,
    pkg_dir: &Path,
    repo_root: Option<&Path>,
    cwd: &Path,
    global: bool,
) -> Result<(bool, Option<String>)> {
    let scope = if global { "user" } else { "project" };
    let run_cwd = if global {
        cwd
    } else {
        repo_root.ok_or_else(|| {
            Error::new(
                "bare_repo",
                "裸仓库没有工作目录，无法安装项目级 claude hook；请加 --global 或 --skip agent",
            )
        })?
    };
    legacy::migrate_before_install(program, repo_root, run_cwd, global)?;
    let pkg = pkg_dir.to_string_lossy().into_owned();
    let args = [
        "plugin",
        "install",
        PLUGIN_NAME,
        "--marketplace",
        &pkg,
        "--scope",
        scope,
        "--json",
    ];
    let out = run_host_cmd(program, run_cwd, &args)?;
    let parsed = serde_json::from_str::<Value>(out.stdout.trim()).ok();
    let json_err = parsed
        .as_ref()
        .is_some_and(|v| v["outcome"] == "error" || v["ok"] == false);
    if !out.success || json_err {
        return Err(Error::new(
            "host_install",
            format_host_failure("claude", "plugin install", &out),
        ));
    }
    let note = if !global {
        Some("项目级配置已写入 .claude/settings.json；本地市场索引登记在 ~/.claude/plugins/".into())
    } else {
        None
    };
    Ok((true, note))
}

fn uninstall_id(program: &Path, run_cwd: &Path, id: &str, scope: &str) -> Result<()> {
    let args = ["plugin", "uninstall", id, "--scope", scope, "--json"];
    let out = run_host_cmd(program, run_cwd, &args)?;
    let parsed = serde_json::from_str::<Value>(out.stdout.trim()).ok();
    let json_err = parsed
        .as_ref()
        .is_some_and(|v| v["outcome"] == "error" || v["ok"] == false);
    if !out.success || json_err {
        return Err(Error::new(
            "host_remove",
            format_host_failure("claude", "plugin uninstall", &out),
        ));
    }
    Ok(())
}

pub fn remove(program: &Path, repo_root: Option<&Path>, cwd: &Path, global: bool) -> Result<bool> {
    let scope = if global { "user" } else { "project" };
    let run_cwd = if global {
        cwd
    } else {
        repo_root.unwrap_or(cwd)
    };
    let (has_cur, has_legacy) = legacy::detect_target_scope(program, repo_root, run_cwd, global);
    if has_cur || !has_legacy {
        uninstall_id(program, run_cwd, PLUGIN_ID, scope)?;
    }
    if has_legacy {
        legacy::uninstall_and_cleanup_marketplace(program, run_cwd, scope)?;
    }
    if !global {
        cleanup_empty_project_settings(run_cwd);
    }
    Ok(true)
}

/// 真实 `claude plugin uninstall --scope project` 会留下 `{"enabledPlugins": {}}`；
/// 若该文件未被 git 跟踪且没有其它字段，顺手删掉并清掉空的 `.claude/`，免得撤掉 exclude 后变成未跟踪文件。
fn cleanup_empty_project_settings(repo_root: &Path) {
    let settings = repo_root.join(".claude").join("settings.json");
    let Ok(text) = std::fs::read_to_string(&settings) else {
        return;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let only_empty_plugins = map.is_empty()
        || (map.len() == 1
            && map
                .get("enabledPlugins")
                .and_then(Value::as_object)
                .is_some_and(|m| m.is_empty()));
    if !only_empty_plugins {
        return;
    }
    let mut cmd = aigit_plugin_kit::git::command(repo_root);
    cmd.args(["ls-files", "--", ".claude/settings.json"]);
    if aigit_plugin_kit::git::output(&mut cmd, None)
        .is_ok_and(|o| o.code == 0 && !o.text().is_empty())
    {
        return;
    }
    if std::fs::remove_file(&settings).is_ok()
        && let Some(dir) = settings.parent()
        && std::fs::read_dir(dir)
            .ok()
            .is_some_and(|mut it| it.next().is_none())
    {
        let _ = std::fs::remove_dir(dir);
    }
}

/// 过渡兼容：旧版本 Claude 本地市场名为 `aigit-local`（插件 ID `aigit-agent@aigit-local`）。
/// 删除条件：所有已用旧版安装过 Claude 插件的机器完成升级（不再存在 `aigit-agent@aigit-local`）后整块删除。
mod legacy {
    use super::*;

    const LEGACY_PLUGIN_ID: &str = "aigit-agent@aigit-local";
    const LEGACY_MARKETPLACE: &str = "aigit-local";

    pub(super) fn is_legacy_id(id: &str) -> bool {
        id == LEGACY_PLUGIN_ID
    }

    /// 检查目标作用域当前是否装有新/旧插件 ID。
    pub(super) fn detect_target_scope(
        program: &Path,
        repo_root: Option<&Path>,
        run_cwd: &Path,
        global: bool,
    ) -> (bool, bool) {
        let want_scope = if global { "user" } else { "project" };
        if let Some(entries) = query_list_entries(program, run_cwd) {
            let mut has_cur = false;
            let mut has_leg = false;
            for entry in &entries {
                if entry["scope"].as_str().unwrap_or("user") != want_scope {
                    continue;
                }
                if !global
                    && let (Some(p), Some(root)) = (entry["projectPath"].as_str(), repo_root)
                    && !platform::same_path(Path::new(p), root)
                {
                    continue;
                }
                let id = entry_id(entry);
                if id == PLUGIN_ID || id == PLUGIN_NAME {
                    has_cur = true;
                } else if is_legacy_id(id) {
                    has_leg = true;
                }
            }
            if has_cur || has_leg {
                return (has_cur, has_leg);
            }
        }
        let path = if global {
            claude_config_dir().map(|d| d.join("settings.json"))
        } else {
            repo_root.map(|r| r.join(".claude/settings.json"))
        };
        path.map(|p| settings_enabled_pair(&p))
            .unwrap_or((false, false))
    }

    pub(super) fn migrate_before_install(
        program: &Path,
        repo_root: Option<&Path>,
        run_cwd: &Path,
        global: bool,
    ) -> Result<()> {
        let (_, has_legacy) = detect_target_scope(program, repo_root, run_cwd, global);
        if !has_legacy {
            return Ok(());
        }
        let scope = if global { "user" } else { "project" };
        uninstall_and_cleanup_marketplace(program, run_cwd, scope)
    }

    pub(super) fn uninstall_and_cleanup_marketplace(
        program: &Path,
        run_cwd: &Path,
        scope: &str,
    ) -> Result<()> {
        uninstall_id(program, run_cwd, LEGACY_PLUGIN_ID, scope)?;
        let still_used = query_list_entries(program, run_cwd)
            .is_some_and(|entries| entries.iter().any(|e| is_legacy_id(entry_id(e))));
        if !still_used && known_marketplaces_has_legacy() {
            let _ = run_host_cmd(
                program,
                run_cwd,
                &["plugin", "marketplace", "remove", LEGACY_MARKETPLACE],
            );
        }
        Ok(())
    }

    fn known_marketplaces_has_legacy() -> bool {
        let Some(path) = claude_config_dir().map(|d| d.join("plugins/known_marketplaces.json"))
        else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        val.as_object()
            .is_some_and(|m| m.contains_key(LEGACY_MARKETPLACE))
    }
}
