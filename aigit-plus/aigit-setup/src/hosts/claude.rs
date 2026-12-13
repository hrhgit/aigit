//! Claude Code 宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/claude/README.md`：
//! - 默认（项目级）：`claude plugin install aigit-agent --marketplace <pkg> --scope project`
//!   写入 `<repo>/.claude/settings.json`（Claude CLI 同时会在 `~/.claude/plugins/known_marketplaces.json` 登记本地市场）。
//! - 全局（`--global`）：`claude plugin install aigit-agent --marketplace <pkg> --scope user`
//!   写入 `~/.claude/settings.json`。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::owned;
use crate::{Error, Result, platform};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const PLUGIN_NAME: &str = "aigit-agent";
const PLUGIN_ID: &str = "aigit-agent@aigit";
/// 项目级配置（相对工作目录根）。
pub const PROJECT_SETTINGS: &str = ".claude/settings.json";

/// 配置里只有 `aigit-agent` 自己的内容：顶层只有 `$schema`、`enabledPlugins`（只含本插件）、
/// `extraKnownMarketplaces`（只含市场 `aigit`）。只用来核对“本次安装从零写出的文件确实是插件的样子”，
/// 不能单凭它认领：用户手写的同样内容也满足它（见 `crate::owned`）。
pub fn settings_only_plugin(bytes: &[u8]) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    map.iter().all(|(k, v)| match k.as_str() {
        "$schema" => v.is_string(),
        "enabledPlugins" => v
            .as_object()
            .is_some_and(|m| m.keys().all(|id| id == PLUGIN_ID || id == PLUGIN_NAME)),
        "extraKnownMarketplaces" => v
            .as_object()
            .is_some_and(|m| m.keys().all(|name| name == "aigit")),
        _ => false,
    })
}

#[derive(Default, Clone, Copy)]
struct ClaudeStatus {
    project_installed: bool,
    local_installed: bool,
    global_installed: bool,
    global_disabled: bool,
}

/// 跨多个工作目录共享的 Claude 一次性只读探测结果（`claude plugin list --json` 最多先问一次）。
pub(crate) struct ClaudeGlobal {
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    config_dir: Option<PathBuf>,
    known_marketplaces: Option<String>,
    affects_global: Vec<String>,
    list_probe: ClaudeListProbe,
}

enum ClaudeListProbe {
    NotQueried,
    Failed { global_installed: bool },
    Ok(ClaudeListCache),
}

struct ClaudeListCache {
    global_installed: bool,
    global_disabled: bool,
    any_project_enabled: bool,
    any_local_enabled: bool,
    project_paths: HashSet<PathBuf>,
    unscoped_project: bool,
    queried_cwd: Option<PathBuf>,
    queried_status: ClaudeStatus,
}

fn canonicalize_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn claude_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".claude"))
}

impl ClaudeGlobal {
    /// 对本次扫描做一次共享探测：挑一个合适的工作目录最多跑一次 `claude plugin list --json`，
    /// 缓存全局配置状态与已登记项目路径集合，供各目录复用。
    pub(crate) fn probe(
        program: PathBuf,
        package: Option<PathBuf>,
        searched_packages: Vec<PathBuf>,
        workdirs: &[PathBuf],
        fallback_dir: Option<&Path>,
    ) -> Self {
        let config_dir = claude_config_dir();
        let (known_marketplaces, affects_global) = build_global_affects(config_dir.as_deref());
        let query_dir = pick_query_dir(workdirs, fallback_dir);
        let any_project_claude = query_dir.is_some_and(|d| d.join(".claude").exists());
        let has_config_dir = config_dir.as_ref().is_some_and(|p| p.exists());

        let list_probe = if !any_project_claude && !has_config_dir {
            ClaudeListProbe::NotQueried
        } else {
            let cwd = query_dir.unwrap_or_else(|| Path::new("."));
            match query_list_entries(&program, cwd) {
                Some(entries) => ClaudeListProbe::Ok(build_list_cache(&entries, query_dir)),
                None => ClaudeListProbe::Failed {
                    global_installed: config_dir
                        .as_deref()
                        .is_some_and(|d| settings_enabled(&d.join("settings.json"))),
                },
            }
        };

        Self {
            program,
            package,
            searched_packages,
            config_dir,
            known_marketplaces,
            affects_global,
            list_probe,
        }
    }

    /// 检查单个工作目录（或 `None` 表示无工作目录/全局模式）；已命中的目录不再起子进程。
    pub(crate) fn inspect_dir(&self, repo_root: Option<&Path>) -> HostInspection {
        let mut affects_project = Vec::new();
        if let Some(root) = repo_root {
            affects_project.push(root.join(".claude/settings.json").display().to_string());
        } else {
            affects_project.push(".claude/settings.json".into());
        }
        if let Some(mp) = &self.known_marketplaces {
            affects_project.push(mp.clone());
        }

        let status = self.status_for(repo_root);
        HostInspection {
            host: Host::Claude,
            program: self.program.clone(),
            package: self.package.clone(),
            searched_packages: self.searched_packages.clone(),
            project_installed: status.project_installed,
            project_outdated: false,
            local_installed: status.local_installed,
            global_installed: status.global_installed,
            global_disabled: status.global_disabled,
            dsh_installed_profiles: Vec::new(),
            dsh_missing_profiles: Vec::new(),
            affects_project,
            affects_global: self.affects_global.clone(),
            note: None,
        }
    }

    fn status_for(&self, repo_root: Option<&Path>) -> ClaudeStatus {
        match (&self.list_probe, repo_root) {
            (ClaudeListProbe::NotQueried, _) => ClaudeStatus::default(),
            (ClaudeListProbe::Failed { global_installed }, None) => ClaudeStatus {
                global_installed: *global_installed,
                ..Default::default()
            },
            (ClaudeListProbe::Failed { global_installed }, Some(root)) => ClaudeStatus {
                project_installed: settings_enabled(&root.join(".claude/settings.json")),
                local_installed: settings_enabled(&root.join(".claude/settings.local.json")),
                global_installed: *global_installed,
                global_disabled: false,
            },
            (ClaudeListProbe::Ok(cache), None) => ClaudeStatus {
                project_installed: cache.any_project_enabled,
                local_installed: cache.any_local_enabled,
                global_installed: cache.global_installed,
                global_disabled: cache.global_disabled,
            },
            (ClaudeListProbe::Ok(cache), Some(root)) => {
                let canon = canonicalize_or_self(root);
                if cache.queried_cwd.as_deref() == Some(canon.as_path()) {
                    return cache.queried_status;
                }
                let has_proj = settings_enabled(&root.join(".claude/settings.json"));
                let has_local_file = root.join(".claude/settings.local.json").is_file();
                if !has_proj && !has_local_file {
                    return ClaudeStatus {
                        project_installed: false,
                        local_installed: false,
                        global_installed: cache.global_installed,
                        global_disabled: cache.global_disabled,
                    };
                }
                if has_proj
                    && !has_local_file
                    && (cache.project_paths.contains(&canon) || cache.unscoped_project)
                {
                    return ClaudeStatus {
                        project_installed: true,
                        local_installed: false,
                        global_installed: cache.global_installed,
                        global_disabled: cache.global_disabled,
                    };
                }
                query_installed(&self.program, Some(root), self.config_dir.as_deref())
            }
        }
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

/// 优先选一个已启用项目级设置且无 `settings.local.json` 的目录作为首次查询的 cwd，
/// 使真实 Claude CLI 一次返回的全部已登记项目条目都带 `enabled: true`。
fn pick_query_dir<'a>(workdirs: &'a [PathBuf], fallback_dir: Option<&'a Path>) -> Option<&'a Path> {
    if let Some(d) = workdirs.iter().find(|d| {
        settings_enabled(&d.join(".claude/settings.json"))
            && !d.join(".claude/settings.local.json").exists()
    }) {
        return Some(d.as_path());
    }
    if let Some(d) = workdirs
        .iter()
        .find(|d| settings_enabled(&d.join(".claude/settings.json")))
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

fn build_list_cache(entries: &[Value], query_dir: Option<&Path>) -> ClaudeListCache {
    let mut global_installed = false;
    let mut global_disabled = false;
    let mut any_project_enabled = false;
    let mut any_local_enabled = false;
    let mut project_paths = HashSet::new();
    let mut unscoped_project = false;

    for entry in entries {
        let id = entry_id(entry);
        if id != PLUGIN_ID && id != PLUGIN_NAME {
            continue;
        }
        let enabled = entry["enabled"].as_bool().unwrap_or(true);
        let scope = entry["scope"].as_str().unwrap_or("user");
        match scope {
            "project" if enabled => {
                any_project_enabled = true;
                match entry["projectPath"].as_str() {
                    Some(p) => {
                        project_paths.insert(canonicalize_or_self(Path::new(p)));
                    }
                    None => unscoped_project = true,
                }
            }
            "local" if enabled => {
                any_local_enabled = true;
            }
            "user" => {
                if enabled {
                    global_installed = true;
                } else {
                    global_disabled = true;
                }
            }
            _ => {}
        }
    }

    let queried_status = parse_claude_list(entries, query_dir);
    ClaudeListCache {
        global_installed,
        global_disabled: global_disabled && !global_installed,
        any_project_enabled,
        any_local_enabled,
        project_paths,
        unscoped_project,
        queried_cwd: query_dir.map(canonicalize_or_self),
        queried_status,
    }
}

/// 只读检查 Claude Code 插件状态：当仓库 `.claude` 和 `~/.claude` 都不存在时不调 `claude plugin list`，
/// 避免在全新 `$HOME` 里提前生成 `~/.claude` 目录。
pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    repo_root: Option<&Path>,
) -> HostInspection {
    let global = ClaudeGlobal::probe(program, package, searched_packages, &[], repo_root);
    global.inspect_dir(repo_root)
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
    let project_installed =
        repo_root.is_some_and(|r| settings_enabled(&r.join(".claude/settings.json")));
    let local_installed =
        repo_root.is_some_and(|r| settings_enabled(&r.join(".claude/settings.local.json")));
    let global_installed = config_dir.is_some_and(|d| settings_enabled(&d.join("settings.json")));
    ClaudeStatus {
        project_installed,
        local_installed,
        global_installed,
        global_disabled: false,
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
    let mut project_installed = false;
    let mut local_installed = false;
    let mut global_installed = false;
    let mut global_disabled = false;
    for entry in entries {
        let id = entry_id(entry);
        if id != PLUGIN_ID && id != PLUGIN_NAME {
            continue;
        }
        let enabled = entry["enabled"].as_bool().unwrap_or(true);
        let scope = entry["scope"].as_str().unwrap_or("user");
        let has_project_settings =
            repo_root.is_none_or(|root| settings_enabled(&root.join(".claude/settings.json")));
        let path_matches = match (entry["projectPath"].as_str(), repo_root) {
            (Some(p), Some(root)) => platform::same_path(Path::new(p), root),
            (None, Some(_)) => has_project_settings,
            _ => true,
        };
        match scope {
            "project" if path_matches && has_project_settings && enabled => {
                project_installed = true;
            }
            "local" if path_matches && enabled => {
                local_installed = true;
            }
            "user" => {
                if enabled {
                    global_installed = true;
                } else {
                    global_disabled = true;
                }
            }
            _ => {}
        }
    }
    ClaudeStatus {
        project_installed,
        local_installed,
        global_installed,
        global_disabled: global_disabled && !global_installed,
    }
}

fn entry_id(entry: &Value) -> &str {
    entry["id"]
        .as_str()
        .or_else(|| entry["pluginId"].as_str())
        .or_else(|| entry["name"].as_str())
        .unwrap_or("")
}

fn settings_enabled(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let Some(map) = val["enabledPlugins"].as_object() else {
        return false;
    };
    map.iter()
        .any(|(k, v)| (k == PLUGIN_ID || k == PLUGIN_NAME) && v == true)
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
    // 动手前记下配置的底子：原来没有（或仍是本程序记过的那份）才在装好后认领。
    let base = (!global).then(|| owned::baseline(run_cwd, &[PROJECT_SETTINGS.to_string()]));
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
    if let Some(base) = &base {
        base.record(PROJECT_SETTINGS, |_, bytes| settings_only_plugin(bytes))?;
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
    // 卸载前这份配置是不是本程序从零写出、且之后没人改过的：只有这样，卸载后留下的空壳才归本程序删。
    let ours = !global && owned::is_owned(run_cwd, PROJECT_SETTINGS);
    uninstall_id(program, run_cwd, PLUGIN_ID, scope)?;
    if !global {
        if ours {
            cleanup_empty_project_settings(run_cwd);
        }
        // 只是去掉不再相符的条目；写不成也不影响判断（不相符的条目本来就不作数）。
        let _ = owned::refresh(run_cwd);
    }
    Ok(true)
}

/// 真实 `claude plugin uninstall --scope project` 会留下 `{"enabledPlugins": {}}`；调用方已确认这份配置
/// 卸载前归本程序，这里再要求它未被 git 跟踪、只剩空的 `enabledPlugins`、`.claude` 不是软链接才删，
/// 并清掉空的 `.claude/`。用户原有或混写过的配置只由宿主去掉自己的键，文件留着。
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
    if owned::tracked_under(repo_root, PROJECT_SETTINGS).is_ok_and(|t| t.is_empty())
        && std::fs::remove_file(&settings).is_ok()
        && let Some(dir) = settings.parent()
        && std::fs::read_dir(dir)
            .ok()
            .is_some_and(|mut it| it.next().is_none())
    {
        let _ = std::fs::remove_dir(dir);
    }
}
