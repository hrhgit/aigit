//! 本机已接入仓库追踪（`~/.local/aigit/repos.json`）、跨仓库登记对齐与常驻插件热重启。

use super::store::{PkgStore, default_root, save_json_atomic};
use aigit_core::Git;
use aigit_core::error::{Error, Result};
use aigit_core::platform;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPOS_FILE: &str = "repos.json";

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReposFile {
    schema: u32,
    repos: Vec<String>,
}

impl Default for ReposFile {
    fn default() -> Self {
        Self {
            schema: 1,
            repos: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RepoPluginSync {
    pub id: String,
    pub registration_updated: bool,
    pub aligned: bool,
    pub restarted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RepoSyncEntry {
    pub repo: String,
    pub plugins: Vec<RepoPluginSync>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RepoSyncReport {
    pub synced: Vec<RepoSyncEntry>,
    pub pruned: Vec<String>,
}

/// 在 `aigit init` / `aigit plugin add` 成功时尽力把仓库公共目录记进默认底座的 `repos.json`。
pub fn remember_repo(common_dir: &Path) {
    let Some(root) = default_root() else {
        return;
    };
    let _ = record_repo(&root, common_dir);
}

/// 显式记录一个仓库公共目录到 `<root>/repos.json`（幂等去重）。
pub fn record_repo(root: &Path, common_dir: &Path) -> Result<bool> {
    let norm = normalize_path(common_dir);
    let key = norm.to_string_lossy().into_owned();
    fs::create_dir_all(root)?;
    let _lock = platform::LockGuard::take(&root.join(".repos.lock"))?;
    let mut data = load_repos(root)?;
    if data.repos.iter().any(|r| same_path_str(r, &key)) {
        return Ok(false);
    }
    data.repos.push(key);
    data.repos.sort();
    save_json_atomic(&root.join(REPOS_FILE), &data)?;
    Ok(true)
}

/// 列出当前记录的全部仓库公共目录。
pub fn list_repos(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(load_repos(root)?
        .repos
        .into_iter()
        .map(PathBuf::from)
        .collect())
}

/// 升级/回退后同步全部已记录仓库：
/// 1. 自动清理已删除或非 aigit 仓库路径，不阻塞其他仓库；
/// 2. 对仓库中已启用的受影响插件，把 `aigit.<id>.registered` 对齐到底座唯一稳定入口；
/// 3. 对支持无参 `install --json` 的已启用插件幂等重跑对齐，自动补齐新版新增钩子与配置；
/// 4. 对运行中的 `daemon: true` 插件，平滑停旧启新完成热切换。
pub fn sync_all_repos(
    store: &PkgStore,
    changed_ids: &[String],
    daemon_ids: &BTreeSet<String>,
    dry_run: bool,
) -> Result<RepoSyncReport> {
    let root = store.root();
    let plugin_ids: Vec<&String> = changed_ids
        .iter()
        .filter(|id| id.as_str() != "core")
        .collect();
    if plugin_ids.is_empty() {
        return Ok(RepoSyncReport::default());
    }

    let data = load_repos(root)?;
    if data.repos.is_empty() {
        return Ok(RepoSyncReport::default());
    }

    let mut pruned = Vec::new();
    let mut synced = Vec::new();

    for raw in &data.repos {
        let common = PathBuf::from(raw);
        if !is_valid_aigit_common(&common) {
            pruned.push(raw.clone());
            continue;
        }
        let repo_dir = repo_workdir_from_common(&common);
        let mut repo_plugins = Vec::new();
        for id in &plugin_ids {
            let is_daemon = daemon_ids.contains(id.as_str());
            if let Some(entry) = sync_one_repo_plugin(store, &repo_dir, id, is_daemon, dry_run) {
                repo_plugins.push(entry);
            }
        }
        if !repo_plugins.is_empty() {
            synced.push(RepoSyncEntry {
                repo: repo_dir.to_string_lossy().into_owned(),
                plugins: repo_plugins,
            });
        }
    }

    if !dry_run && !pruned.is_empty() {
        let _lock = platform::LockGuard::take(&root.join(".repos.lock"))?;
        let mut data = load_repos(root)?;
        data.repos
            .retain(|path| !pruned.contains(path) || is_valid_aigit_common(Path::new(path)));
        save_json_atomic(&root.join(REPOS_FILE), &data)?;
    }

    Ok(RepoSyncReport { synced, pruned })
}

fn sync_one_repo_plugin(
    store: &PkgStore,
    repo_dir: &Path,
    id: &str,
    is_daemon: bool,
    dry_run: bool,
) -> Option<RepoPluginSync> {
    let bin = store.stable_bin(&format!("aigit-{id}"));
    if !bin.is_file() {
        return None;
    }
    let git = Git::around(repo_dir);
    let has_override = git
        .config(&format!("aigit.{id}.program"))
        .ok()
        .flatten()
        .is_some_and(|v| !v.trim().is_empty());
    if has_override {
        return None;
    }
    let has_registered = git
        .config_local_all(&format!("aigit.{id}.registered"))
        .ok()
        .is_some_and(|v| !v.is_empty());
    let has_point = ["aigit.onEvent", "aigit.preLand", "aigit.status"]
        .iter()
        .any(|key| {
            git.config_local_all(key)
                .ok()
                .is_some_and(|vals| vals.iter().any(|v| v == id))
        });
    let daemon_status = if is_daemon {
        run_plugin_json(store, &bin, repo_dir, &["status", "--json"])
    } else {
        None
    };
    let daemon_running = daemon_status
        .as_ref()
        .is_some_and(|v| v["running"].as_bool() == Some(true));
    let daemon_installed = daemon_status
        .as_ref()
        .is_some_and(|v| v["installed"].as_bool() == Some(true));

    if !has_registered && !has_point && !daemon_running && !daemon_installed {
        return None;
    }

    let mut result = RepoPluginSync {
        id: id.to_string(),
        registration_updated: false,
        aligned: false,
        restarted: false,
        pid: None,
        warning: None,
    };

    if dry_run {
        result.aligned = has_registered || has_point || daemon_installed;
        result.restarted = daemon_running;
        return Some(result);
    }

    // 1. 若用户未通过 `aigit.<id>.program` 显式钉死路径，则把 `registered` 对齐到底座稳定入口。
    if has_registered || has_point {
        let reg_key = format!("aigit.{id}.registered");
        let cur = git
            .config_local_all(&reg_key)
            .ok()
            .and_then(|v| v.into_iter().last());
        let target_str = bin.to_string_lossy().into_owned();
        if cur.as_deref() != Some(target_str.as_str())
            && git.config_local_set(&reg_key, &target_str).is_ok()
        {
            result.registration_updated = true;
        }
    }

    // 2. 幂等重跑 `<bin> install --json` 以补齐新版新增配置/钩子点；
    //    若该插件的 install 需要额外必选参数（clap 退出码 2 或 error=="usage"），温和跳过。
    match run_plugin_raw(store, &bin, repo_dir, &["install", "--json"]) {
        Ok(out) if out.status.success() => {
            result.aligned = true;
        }
        Ok(out) => {
            let parsed: Option<Value> = serde_json::from_slice(&out.stdout).ok();
            let is_usage = out.status.code() == Some(2)
                || parsed
                    .as_ref()
                    .and_then(|v| v["error"].as_str())
                    .is_some_and(|code| code == "usage");
            if !is_usage {
                let msg = parsed
                    .as_ref()
                    .and_then(|v| v["message"].as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string());
                result.warning = Some(format!("登记对齐失败：{msg}"));
            }
        }
        Err(e) => {
            result.warning = Some(format!("无法运行登记对齐：{e}"));
        }
    }

    // 3. 若常驻服务正在跑，执行平滑停旧启新。
    if daemon_running {
        match restart_daemon(store, &bin, repo_dir) {
            Ok(pid) => {
                result.restarted = true;
                result.pid = pid;
            }
            Err(msg) => {
                result.warning = Some(match result.warning.take() {
                    Some(prev) => format!("{prev}；热重启失败：{msg}"),
                    None => format!("热重启失败：{msg}"),
                });
            }
        }
    }

    Some(result)
}

fn restart_daemon(
    store: &PkgStore,
    bin: &Path,
    repo_dir: &Path,
) -> std::result::Result<Option<u64>, String> {
    let stop = run_plugin_raw(store, bin, repo_dir, &["stop", "--json"])
        .map_err(|e| format!("停止旧进程失败：{e}"))?;
    if !stop.status.success() {
        return Err(extract_error(&stop));
    }
    let start = run_plugin_raw(store, bin, repo_dir, &["start", "--json"])
        .map_err(|e| format!("启动新进程失败：{e}"))?;
    if !start.status.success() {
        return Err(extract_error(&start));
    }
    let pid = serde_json::from_slice::<Value>(&start.stdout)
        .ok()
        .and_then(|v| v["pid"].as_u64());
    Ok(pid)
}

fn extract_error(out: &std::process::Output) -> String {
    serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.is_empty() {
                format!("退出码 {:?}", out.status.code())
            } else {
                err
            }
        })
}

fn run_plugin_json(store: &PkgStore, bin: &Path, repo_dir: &Path, args: &[&str]) -> Option<Value> {
    let out = run_plugin_raw(store, bin, repo_dir, args).ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn run_plugin_raw(
    store: &PkgStore,
    bin: &Path,
    repo_dir: &Path,
    args: &[&str],
) -> io::Result<std::process::Output> {
    let aigit_bin = store.stable_bin("aigit");
    let aigit_exe = if aigit_bin.is_file() {
        aigit_bin
    } else {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("aigit"))
    };
    let mut path_entries = vec![store.bin_dir()];
    if let Some(cur) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&cur));
    }
    let joined_path = std::env::join_paths(path_entries).unwrap_or_default();

    let mut cmd = Command::new(bin);
    cmd.current_dir(repo_dir)
        .args(args)
        .env("AIGIT_EXE", aigit_exe)
        .env("AIGIT_INSTALL_ROOT", store.root())
        .env("PATH", joined_path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_PREFIX")
        .env_remove("AIGIT_DIR");
    cmd.output()
}

fn is_valid_aigit_common(common: &Path) -> bool {
    common.is_dir() && common.join("HEAD").is_file() && common.join("aigit").is_dir()
}

fn repo_workdir_from_common(common: &Path) -> PathBuf {
    // 主检出、单独的 git 目录和裸仓库的关联检出共用同一套定位规则。
    if let Ok(center) = crate::center::Center::open(common)
        && let Ok(trees) = crate::workdir::worktree::list(&center)
        && let Some(tree) = trees.into_iter().next()
    {
        return tree.root;
    }
    common.to_path_buf()
}

fn load_repos(root: &Path) -> Result<ReposFile> {
    let path = root.join(REPOS_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            let data: ReposFile = serde_json::from_slice(&bytes)
                .map_err(|e| Error::new("state", format!("{} 无效：{e}", path.display())))?;
            if data.schema != 1 {
                return Err(Error::new(
                    "state",
                    format!("{} 的格式版本不受支持", path.display()),
                ));
            }
            Ok(data)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ReposFile::default()),
        Err(e) => Err(e.into()),
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn same_path_str(a: &str, b: &str) -> bool {
    if platform::NAMES_FOLD {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}
