//! 本机已接入仓库追踪（`~/.local/aigit/repos.json`）、跨仓库登记对齐与常驻插件交接。

use super::store::{PkgStore, default_root, save_json_atomic};
use aigit_core::Git;
use aigit_core::error::{Error, Result};
use aigit_core::platform;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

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
    pub handoff_pending: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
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

fn plugin_command(store: &PkgStore, bin: &Path, repo_dir: &Path, args: &[&str]) -> Command {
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
    cmd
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
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ReposFile::default()),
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

mod handoff;

fn daemon_status(store: &PkgStore, repo: &Path, id: &str) -> Result<Value> {
    let exe = store.executable(id, None)?;
    let output = plugin_command(store, &exe, repo, &["status", "--json"]).output()?;
    let status: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    if !output.status.success() || status["ok"] == false || !status["running"].is_boolean() {
        return Err(Error::new(
            "daemon_status",
            format!(
                "{} 无法核对 {id}：{}",
                repo.display(),
                extract_error(&output)
            ),
        ));
    }
    Ok(status)
}

#[derive(Serialize)]
struct Usage {
    id: String,
    repo: PathBuf,
    common: PathBuf,
    registered: bool,
    running: bool,
}

// 登记只看本仓库，用户指定的程序还要看全局等生效配置。各取一次，整包复用。
struct Registrations {
    points: BTreeSet<String>,
    keys: BTreeSet<String>,
    programs: BTreeSet<String>,
}

fn matching_config(git: &Git, args: &[&str]) -> Result<String> {
    let out = git.exec(args, &[], None)?;
    match out.code {
        0 => Ok(out.stdout),
        1 => Ok(String::new()),
        _ => Err(Error::new(
            "git",
            format!("查询插件登记失败：{}", out.stderr.trim()),
        )),
    }
}

impl Registrations {
    fn read(common: &Path) -> Result<Self> {
        let git = Git::new(common);
        let points_by_key = crate::plugin::all_points().map(|(_, key)| key.to_ascii_lowercase());
        let point_names = points_by_key
            .iter()
            .filter_map(|key| key.strip_prefix("aigit."))
            .collect::<Vec<_>>();
        let pattern = format!(
            r"^aigit\.({}|daemon\..+|.+\.registered)$",
            point_names.join("|")
        );
        let local = matching_config(
            &git,
            &["config", "--local", "--null", "--get-regexp", &pattern],
        )?;
        let mut points = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for record in local.split_terminator('\0') {
            let Some((key, value)) = record.split_once('\n') else {
                continue;
            };
            if points_by_key.iter().any(|point| point == key) {
                points.insert(value.to_owned());
            } else if !value.is_empty() {
                keys.insert(key.to_owned());
            }
        }
        let effective = matching_config(
            &git,
            &["config", "--null", "--get-regexp", r"^aigit\..+\.program$"],
        )?;
        let mut programs = BTreeSet::new();
        for record in effective.split_terminator('\0') {
            let (key, value) = record.split_once('\n').unwrap_or((record, ""));
            if value.trim().is_empty() {
                programs.remove(key);
            } else {
                programs.insert(key.to_owned());
            }
        }
        Ok(Self {
            points,
            keys,
            programs,
        })
    }

    fn usage(
        &self,
        store: &PkgStore,
        common: &Path,
        repo: &Path,
        id: &str,
        daemon: bool,
        pending: bool,
    ) -> Result<Option<Usage>> {
        let registered =
            self.keys.contains(&format!("aigit.{id}.registered")) || self.points.contains(id);
        let tick = self.keys.contains(&format!("aigit.daemon.{id}"));
        if !registered && !tick && !daemon {
            return Ok(None);
        }
        if self.programs.contains(&format!("aigit.{id}.program")) {
            return Ok(None);
        }
        let mut running = false;
        let mut installed = false;
        if daemon {
            // 从激活版本直接问，即使稳定入口丢失也能在修复前取到状态。
            let status = daemon_status(store, repo, id)?;
            running = status["running"] == true || (pending && status["paused"] != true);
            installed = status["installed"] == true;
        }
        Ok((registered || tick || running || installed).then(|| Usage {
            id: id.into(),
            repo: repo.to_owned(),
            common: common.to_owned(),
            registered,
            running,
        }))
    }
}

#[derive(Default)]
pub(super) struct RepoPlan {
    users: Vec<Usage>,
    pruned: Vec<String>,
    pending: BTreeSet<(PathBuf, String)>,
}

const PENDING: &str = "handoff.json";

impl RepoPlan {
    pub fn load(store: &PkgStore) -> Result<Self> {
        let mut plan = Self::default();
        let file = store.root().join(PENDING);
        if file.try_exists()? {
            plan.pending = super::store::read_json(&file)?;
        }
        Ok(plan)
    }

    pub fn forget(&mut self, ids: &[String]) {
        self.pending.retain(|(_, id)| !ids.contains(id));
    }

    pub fn prepare(store: &PkgStore, ids: &[String], daemons: &BTreeSet<String>) -> Result<Self> {
        let mut plan = Self::load(store)?;
        for raw in load_repos(store.root())?.repos {
            let common = PathBuf::from(&raw);
            if !is_valid_aigit_common(&common) {
                plan.pruned.push(raw);
                plan.pending.retain(|(dir, _)| *dir != common);
                continue;
            }
            let repo = repo_workdir_from_common(&common);
            let registered = Registrations::read(&common)?;
            for id in ids
                .iter()
                .filter(|id| !matches!(id.as_str(), "core" | "daemon"))
            {
                let daemon = daemons.contains(id);
                let key = (common.clone(), id.clone());
                let pending = plan.pending.remove(&key);
                if let Some(user) = registered.usage(store, &common, &repo, id, daemon, pending)? {
                    if user.running {
                        plan.pending.insert(key);
                    }
                    plan.users.push(user);
                }
            }
        }
        Ok(plan)
    }

    // 运行清单和入口一起提交，切换失败时不能留下会误叫醒服务的记录。
    pub fn remember(
        &self,
        store: &PkgStore,
        tx: &mut super::transaction::Transaction<'_>,
    ) -> Result<()> {
        let path = store.root().join(PENDING);
        if !self.pending.is_empty() {
            tx.write_json(&path, &self.pending)?;
        } else if path.try_exists()? {
            tx.remove_file(&path)?;
        }
        Ok(())
    }

    pub fn align(mut self, store: &PkgStore, dry_run: bool) -> RepoSyncReport {
        let mut report = RepoSyncReport {
            pruned: std::mem::take(&mut self.pruned),
            ..Default::default()
        };
        let mut checks = Vec::new();
        for user in &self.users {
            let repo = user.repo.to_string_lossy();
            if report.synced.last().is_none_or(|entry| entry.repo != repo) {
                report.synced.push(RepoSyncEntry {
                    repo: repo.into_owned(),
                    plugins: vec![],
                });
            }
            let index = report.synced.len() - 1;
            let plugins = &mut report.synced[index].plugins;
            if user.running && !dry_run {
                checks.push((index, plugins.len(), user));
            }
            plugins.push(user.align(store, dry_run));
        }
        if !dry_run {
            let deadline = Instant::now() + handoff::BUDGET;
            std::thread::scope(|scope| {
                let jobs: Vec<_> = checks
                    .into_iter()
                    .map(|(i, j, user)| {
                        let job = scope.spawn(move || handoff::check(store, user, deadline));
                        (i, j, user, job)
                    })
                    .collect();
                for (i, j, user, job) in jobs {
                    let result = &mut report.synced[i].plugins[j];
                    match job.join().expect("handoff worker") {
                        Ok(state) => {
                            result.pid = state.pid;
                            result.handoff_pending = state.outdated;
                            result.restarted = !state.outdated;
                            self.pending.remove(&(user.common.clone(), user.id.clone()));
                        }
                        Err(message) => {
                            result.warning = Some(match result.warning.take() {
                                Some(previous) => format!("{previous}，{message}"),
                                None => message,
                            });
                        }
                    }
                }
            });
            if let Err(e) = self.finish(store, &report.pruned) {
                report.error = Some(e.to_string());
            }
        }
        report
    }

    fn finish(&self, store: &PkgStore, pruned: &[String]) -> Result<()> {
        let file = store.root().join(PENDING);
        if self.pending.is_empty() {
            platform::remove_entrypoint(&file)?;
        } else {
            save_json_atomic(&file, &self.pending)?;
        }
        if !pruned.is_empty() {
            let _lock = platform::LockGuard::take(&store.root().join(".repos.lock"))?;
            let mut data = load_repos(store.root())?;
            data.repos
                .retain(|path| !pruned.contains(path) || is_valid_aigit_common(Path::new(path)));
            save_json_atomic(&store.root().join(REPOS_FILE), &data)?;
        }
        Ok(())
    }
}

impl Usage {
    fn align(&self, store: &PkgStore, dry_run: bool) -> RepoPluginSync {
        let mut result = RepoPluginSync {
            id: self.id.clone(),
            registration_updated: false,
            aligned: false,
            restarted: false,
            handoff_pending: false,
            pid: None,
            warning: None,
        };
        if dry_run {
            result.aligned = true;
        } else if let Err(e) = self.register(store, &mut result) {
            result.warning = Some(format!("登记对齐失败：{e}"));
        }
        result
    }

    fn register(&self, store: &PkgStore, result: &mut RepoPluginSync) -> Result<()> {
        let bin = store.stable_bin(&format!("aigit-{}", self.id));
        let git = Git::new(&self.common);
        let key = format!("aigit.{}.registered", self.id);
        let path = bin.to_string_lossy();
        if self.registered
            && git.config_local_all(&key)?.last().map(String::as_str) != Some(path.as_ref())
        {
            git.config_local_set(&key, &path)?;
            result.registration_updated = true;
        }
        let out = plugin_command(store, &bin, &self.repo, &["install", "--json"]).output()?;
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        // 有必填参数的 install 不能替用户填，例如 multi 的远端。
        if parsed["error"] == "usage" || (out.status.code() == Some(2) && parsed.is_null()) {
            return Ok(());
        }
        if !out.status.success() || parsed["ok"] == false {
            return Err(Error::new("install", extract_error(&out)));
        }
        if self.registered
            && git.config_local_all(&key)?.last().map(String::as_str) != Some(path.as_ref())
        {
            return Err(Error::new(
                "registration",
                format!("{key} 未指向 {}", bin.display()),
            ));
        }
        result.aligned = true;
        Ok(())
    }
}

pub(super) fn uninstall(
    store: &PkgStore,
    ids: &[String],
    explicit: bool,
    dry_run: bool,
) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let installed = store.list()?;
    let mut users = Vec::new();
    let repos = list_repos(store.root())?;
    let mut registrations = BTreeMap::new();
    for id in ids.iter().filter(|id| *id != "core") {
        let daemon = installed.iter().any(|unit| unit.id == *id && unit.daemon);
        if id == "daemon" {
            // 全机服务单独列出受管仓库，不能对每个已知仓库运行 install。
            let exe = store.executable(id, None)?;
            let out = plugin_command(store, &exe, store.root(), &["status", "--json"]).output()?;
            let status: Value = serde_json::from_slice(&out.stdout)?;
            let rows = status["repos"]
                .as_array()
                .filter(|_| out.status.success() && status["ok"] == true)
                .ok_or_else(|| Error::new("daemon_status", extract_error(&out)))?;
            for row in rows {
                let common: PathBuf = serde_json::from_value(row["dir"].clone())?;
                users.push(Usage {
                    id: id.clone(),
                    repo: repo_workdir_from_common(&common),
                    common,
                    registered: false,
                    running: false,
                });
            }
            continue;
        }
        for common in repos.iter().filter(|p| is_valid_aigit_common(p)) {
            let (repo, registered) = match registrations.entry(common) {
                std::collections::btree_map::Entry::Vacant(slot) => slot.insert((
                    repo_workdir_from_common(common),
                    Registrations::read(common)?,
                )),
                std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            };
            if let Some(user) = registered.usage(store, common, repo, id, daemon, false)? {
                users.push(user);
            }
        }
    }
    if !users.is_empty() && !explicit {
        let names = users
            .iter()
            .map(|u| format!("{}（{}）", u.repo.display(), u.id))
            .collect::<Vec<_>>();
        let message = format!(
            "仍有仓库在用：{}。加 --uninstall-repos 会逐仓库执行插件自己的卸载，可能清理远端引用",
            names.join("、")
        );
        return Err(Error::new("plugin_in_use", message).with(json!({"repos": users})));
    }
    if dry_run {
        return Ok(());
    }
    for user in users {
        let exe = store.executable(&user.id, None)?;
        let out = plugin_command(store, &exe, &user.repo, &["uninstall", "--json"]).output()?;
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        if !out.status.success() || parsed["ok"] == false {
            return Err(Error::new(
                "uninstall",
                format!(
                    "{} 卸载 {} 失败：{}",
                    user.repo.display(),
                    user.id,
                    extract_error(&out)
                ),
            ));
        }
        if installed.iter().any(|u| u.id == user.id && u.daemon)
            && daemon_status(store, &user.repo, &user.id)?["running"] == true
        {
            return Err(Error::new(
                "uninstall",
                format!(
                    "{} 的 {} 卸载后仍在运行，已保留程序",
                    user.repo.display(),
                    user.id
                ),
            ));
        }
        crate::plugin::remove(&user.common, &user.id, Default::default())?;
        let git = Git::new(&user.common);
        let key = format!("aigit.daemon.{}", user.id);
        if !git.config_local_all(&key)?.is_empty() {
            git.config_local_unset_all(&key, None)?;
        }
    }
    Ok(())
}
