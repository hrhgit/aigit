use super::config::{
    PLUGIN_ID, PLUGIN_NAME, PROJECT_SETTINGS, can_claim, claude_config_dir, enabled,
    preserve_config, preserve_user_market, read_config,
};
use super::market::{self, CacheState};
use aigit_host_kit::setup::{
    baseline_owned, format_host_failure, is_setup_owned, refresh_owned_under, run_host_cmd,
    tracked_under,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub(super) struct Protection {
    pub(super) includes_global: bool,
    pub(super) block_removal: bool,
    pub(super) problem: &'static str,
    pub(super) hint: &'static str,
}

#[derive(Debug, Clone)]
pub(super) struct HostInspection {
    pub(super) project_installed: bool,
    pub(super) project_outdated: bool,
    pub(super) protection: Option<Protection>,
    pub(super) local_installed: bool,
    pub(super) global_installed: bool,
    pub(super) global_disabled: bool,
    pub(super) affects_project: Vec<String>,
    pub(super) affects_global: Vec<String>,
}

impl HostInspection {
    pub(super) fn protected(&self, global: bool) -> Option<Protection> {
        self.protection.filter(|p| !global || p.includes_global)
    }

    pub(super) fn is_ready(&self, global: bool) -> bool {
        self.active_scope(global).is_some() && !self.project_outdated
    }

    pub(super) fn active_scope(&self, global: bool) -> Option<&'static str> {
        if self.protected(global).is_some() {
            return None;
        }
        if !global {
            if self.local_installed {
                return Some("local");
            }
            if self.project_installed {
                return Some("project");
            }
        }
        (self.global_installed && !self.global_disabled).then_some("global")
    }

    pub(super) fn affects(&self, global: bool) -> Vec<String> {
        if global {
            self.affects_global.clone()
        } else {
            self.affects_project.clone()
        }
    }
}

#[derive(Default, Clone, Copy)]
struct ClaudeStatus {
    project_installed: bool,
    local_installed: bool,
    global_installed: bool,
    global_disabled: bool,
}

/// Shared read-only probe across multiple worktrees (`claude plugin list --json` once).
pub(crate) struct ClaudeGlobal {
    program: PathBuf,
    package: Option<PathBuf>,
    known_marketplaces: Option<String>,
    affects_global: Vec<String>,
    list: Option<ClaudeList>,
    user_enabled: Option<bool>,
    preserve_market: bool,
}

#[derive(Default)]
struct ClaudeList {
    caches: Vec<Value>,
    user: Option<bool>,
    project: HashSet<PathBuf>,
    local: HashSet<PathBuf>,
    unscoped_project: bool,
    unscoped_local: bool,
    queried_cwd: Option<PathBuf>,
}

fn canonicalize_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl ClaudeGlobal {
    pub(super) fn inspect_cache(&self, hooks: &Value) -> CacheState {
        let mut state = CacheState::Clean;
        if let Some(list) = &self.list {
            for entry in &list.caches {
                match market::inspect_entry(entry, hooks) {
                    CacheState::Clean => {}
                    CacheState::Stale => state = CacheState::Stale,
                    conflict @ CacheState::Conflict(_) => return conflict,
                }
            }
        }
        state
    }

    pub(crate) fn probe(
        program: PathBuf,
        package: Option<PathBuf>,
        workdirs: &[PathBuf],
        fallback_dir: Option<&Path>,
    ) -> Self {
        let config_dir = claude_config_dir();
        let (known_marketplaces, affects_global) = build_global_affects(config_dir.as_deref());
        let query_dir = pick_query_dir(workdirs, fallback_dir);
        let has_config_dir = config_dir.as_ref().is_some_and(|p| p.exists());

        let list = if has_config_dir {
            query_list(&program, query_dir)
        } else {
            None
        };
        let user = config_dir
            .as_ref()
            .map(|d| read_config(&d.join("settings.json")))
            .unwrap_or_default();
        let preserve_market =
            preserve_user_market(config_dir.as_deref(), &user, package.as_deref());

        Self {
            program,
            package,
            known_marketplaces,
            affects_global,
            list,
            user_enabled: enabled(&user),
            preserve_market,
        }
    }

    pub(crate) fn inspect_dir(&self, repo_root: Option<&Path>, outdated: bool) -> HostInspection {
        let mut affects_project = Vec::new();
        if let Some(root) = repo_root {
            affects_project.push(root.join(".claude/settings.json").display().to_string());
        } else {
            affects_project.push(".claude/settings.json".into());
        }
        if let Some(mp) = &self.known_marketplaces {
            affects_project.push(mp.clone());
        }

        let config = |path: &str| {
            repo_root
                .map(|dir| read_config(&dir.join(path)))
                .unwrap_or_else(|| Value::Object(Default::default()))
        };
        let project = config(PROJECT_SETTINGS);
        let local = config(".claude/settings.local.json");
        let foreign = self.preserve_market
            || [&project, &local]
                .iter()
                .any(|v| preserve_config(v, self.package.as_deref()));
        let (project, local) = (enabled(&project), enabled(&local));
        let status = self.status_for(repo_root, project, local);
        let protection = if foreign {
            Some(Protection {
                includes_global: self.preserve_market,
                block_removal: true,
                problem: "无法核实 Claude 配置或同名 aigit 市场来源，保留原设置",
                hint: "请核对 Claude 的 plugins/known_marketplaces.json 和各层 extraKnownMarketplaces 中 aigit 的来源",
            })
        } else if local == Some(false) || (project == Some(false) && !status.local_installed) {
            Some(Protection {
                includes_global: false,
                block_removal: false,
                problem: "目录内已停用 hook，保留原设置",
                hint: "如需启用，请核对相应目录的 .claude/settings.local.json 和 .claude/settings.json 中的 enabledPlugins",
            })
        } else {
            None
        };
        HostInspection {
            project_installed: !foreign && status.project_installed,
            project_outdated: outdated,
            protection,
            local_installed: !foreign && status.local_installed,
            global_installed: !self.preserve_market && status.global_installed,
            global_disabled: !self.preserve_market && status.global_disabled,
            affects_project,
            affects_global: self.affects_global.clone(),
        }
    }

    fn status_for(
        &self,
        root: Option<&Path>,
        project: Option<bool>,
        local: Option<bool>,
    ) -> ClaudeStatus {
        let user = match &self.list {
            Some(list) => list
                .user
                .map(|enabled| self.user_enabled.unwrap_or(enabled)),
            None => self.user_enabled,
        };
        let mut status = ClaudeStatus {
            global_installed: user == Some(true),
            global_disabled: self.user_enabled == Some(false) || user == Some(false),
            ..Default::default()
        };
        let Some(root) = root else { return status };
        let canon = canonicalize_or_self(root);
        let recheck = self.list.as_ref().is_some_and(|list| {
            list.queried_cwd.as_ref() != Some(&canon)
                && (root.join(".claude/settings.local.json").is_file()
                    || project == Some(true)
                        && !list.project.contains(&canon)
                        && !list.unscoped_project)
        });
        let targeted;
        let list = if recheck {
            targeted = query_list(&self.program, Some(root));
            targeted.as_ref()
        } else {
            self.list.as_ref()
        };
        status.project_installed = project == Some(true)
            && list.is_none_or(|l| l.project.contains(&canon) || l.unscoped_project);
        status.local_installed = match list {
            Some(l) => {
                local != Some(false)
                    && (l.local.contains(&canon) || (local == Some(true) && l.unscoped_local))
            }
            None => local == Some(true),
        };
        status
    }
}

fn build_global_affects(config_dir: Option<&Path>) -> (Option<String>, Vec<String>) {
    let mut affects_global = Vec::new();
    let known_marketplaces = if let Some(dir) = config_dir {
        let mp = dir
            .join("plugins/known_marketplaces.json")
            .display()
            .to_string();
        affects_global.push(dir.join("settings.json").display().to_string());
        affects_global.push(mp.clone());
        Some(mp)
    } else {
        affects_global.push("~/.claude/settings.json".into());
        None
    };
    (known_marketplaces, affects_global)
}

fn pick_query_dir<'a>(workdirs: &'a [PathBuf], fallback_dir: Option<&'a Path>) -> Option<&'a Path> {
    if let Some(d) = workdirs.iter().find(|d| {
        enabled(&read_config(&d.join(PROJECT_SETTINGS))) == Some(true)
            && !d.join(".claude/settings.local.json").exists()
    }) {
        return Some(d.as_path());
    }
    if let Some(d) = workdirs
        .iter()
        .find(|d| enabled(&read_config(&d.join(PROJECT_SETTINGS))) == Some(true))
    {
        return Some(d.as_path());
    }
    if let Some(d) = workdirs.iter().find(|d| d.join(".claude").exists()) {
        return Some(d.as_path());
    }
    if let Some(d) = fallback_dir
        && d.join(".claude").exists()
    {
        return Some(d);
    }
    workdirs.first().map(PathBuf::as_path).or(fallback_dir)
}

fn query_list(program: &Path, root: Option<&Path>) -> Option<ClaudeList> {
    let entries = query_list_entries(program, root.unwrap_or_else(|| Path::new(".")))?;
    let mut list = ClaudeList {
        queried_cwd: root.map(canonicalize_or_self),
        ..Default::default()
    };
    for entry in entries {
        if !matches!(entry_id(&entry), PLUGIN_ID | PLUGIN_NAME) {
            continue;
        }
        if entry.get("installPath").is_some() {
            list.caches.push(entry.clone());
        }
        let Some(enabled) = entry["enabled"].as_bool() else {
            continue;
        };
        let (paths, without_path) = match entry["scope"].as_str() {
            Some("user") if entry["projectPath"].is_null() => {
                list.user = Some(list.user.unwrap_or(false) || enabled);
                continue;
            }
            Some("project") if enabled => (&mut list.project, &mut list.unscoped_project),
            Some("local") if enabled => (&mut list.local, &mut list.unscoped_local),
            _ => continue,
        };
        match &entry["projectPath"] {
            Value::String(path) if Path::new(path).is_absolute() => {
                paths.insert(canonicalize_or_self(Path::new(path)));
            }
            Value::Null => *without_path = true,
            _ => {}
        }
    }
    Some(list)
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

fn entry_id(entry: &Value) -> &str {
    entry["id"]
        .as_str()
        .or_else(|| entry["pluginId"].as_str())
        .or_else(|| entry["name"].as_str())
        .unwrap_or("")
}

pub fn install(program: &Path, pkg_dir: &Path, run_cwd: &Path, global: bool) -> Result<(), String> {
    let scope = if global { "user" } else { "project" };
    let base = (!global)
        .then(|| baseline_owned(run_cwd, &[PROJECT_SETTINGS.to_string()]))
        .transpose()
        .map_err(|e| e.message)?;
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
        return Err(format_host_failure("claude", "plugin install", &out));
    }
    if let Some(base) = &base {
        base.record(PROJECT_SETTINGS, |_, bytes| {
            can_claim(run_cwd, Some(pkg_dir), bytes)
        })
        .map_err(|e| e.message)?;
    }
    Ok(())
}

fn uninstall_id(program: &Path, run_cwd: &Path, id: &str, scope: &str) -> Result<(), String> {
    let args = ["plugin", "uninstall", id, "--scope", scope, "--json"];
    let out = run_host_cmd(program, run_cwd, &args)?;
    let parsed = serde_json::from_str::<Value>(out.stdout.trim()).ok();
    let json_err = parsed
        .as_ref()
        .is_some_and(|v| v["outcome"] == "error" || v["ok"] == false);
    if !out.success || json_err {
        return Err(format_host_failure("claude", "plugin uninstall", &out));
    }
    Ok(())
}

pub fn remove(program: &Path, run_cwd: &Path, global: bool) -> Result<(), String> {
    let scope = if global { "user" } else { "project" };
    let ours = !global && is_setup_owned(run_cwd, PROJECT_SETTINGS);
    uninstall_id(program, run_cwd, PLUGIN_ID, scope)?;
    if !global {
        if ours {
            cleanup_empty_project_settings(run_cwd);
        }
        let _ = refresh_owned_under(run_cwd, PROJECT_SETTINGS);
    }
    Ok(())
}

fn cleanup_empty_project_settings(repo_root: &Path) {
    if !aigit_plugin_kit::owned::parents_real(repo_root, PROJECT_SETTINGS) {
        return;
    }
    let settings = repo_root.join(".claude").join("settings.json");
    if !std::fs::symlink_metadata(&settings).is_ok_and(|m| m.file_type().is_file()) {
        return;
    }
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
    if tracked_under(repo_root, PROJECT_SETTINGS).is_ok_and(|t| t.is_empty())
        && std::fs::remove_file(&settings).is_ok()
        && let Some(dir) = settings.parent()
        && std::fs::read_dir(dir)
            .ok()
            .is_some_and(|mut it| it.next().is_none())
    {
        let _ = std::fs::remove_dir(dir);
    }
}
