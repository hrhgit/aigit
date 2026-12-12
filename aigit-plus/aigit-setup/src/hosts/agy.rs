//! Antigravity（`agy`）宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/agy/README.md`：
//! - 默认（项目级）：把插件包目录复制到 `<repo>/.agents/plugins/aigit-agent/`；
//! - 全局（`--global`）：运行 `agy plugin install <pkg>`（装到 `~/.gemini/config/plugins/aigit-agent/`）。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::{Error, Result, platform};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const PLUGIN_NAME: &str = "aigit-agent";

pub fn project_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".agents").join("plugins").join(PLUGIN_NAME)
}

fn global_plugins_dir() -> Option<PathBuf> {
    platform::home_dir().map(|h| h.join(".gemini").join("config").join("plugins"))
}

/// 跨多个工作目录共享的 `agy` 一次性只读探测结果：
/// 全局插件列表（`agy plugin list --json`）与源插件包内容各只读一次。
pub(crate) struct AgyGlobal {
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    package_files: Option<BTreeMap<PathBuf, Vec<u8>>>,
    global_installed: bool,
    global_disabled: bool,
    affects_global: Vec<String>,
}

impl AgyGlobal {
    pub(crate) fn probe(
        program: PathBuf,
        package: Option<PathBuf>,
        searched_packages: Vec<PathBuf>,
        cwd: Option<&Path>,
    ) -> Self {
        let global_root = global_plugins_dir();
        let (global_installed, global_disabled) = match &global_root {
            Some(dir) if dir.exists() => query_global(&program, dir, cwd),
            _ => (false, false),
        };
        let affects_global = match &global_root {
            Some(d) => vec![d.join(PLUGIN_NAME).display().to_string()],
            None => vec!["~/.gemini/config/plugins/aigit-agent/".into()],
        };
        let package_files = package.as_deref().and_then(|src| collect_files(src).ok());
        Self {
            program,
            package,
            searched_packages,
            package_files,
            global_installed,
            global_disabled,
            affects_global,
        }
    }

    /// 检查单个工作目录的项目级 `.agents/plugins/aigit-agent/`（纯本地读，不起子进程）。
    pub(crate) fn inspect_dir(&self, repo_root: Option<&Path>) -> HostInspection {
        let proj_dir = repo_root.map(project_dir);
        let project_installed = proj_dir
            .as_ref()
            .is_some_and(|d| d.join("plugin.json").is_file() && d.join("hooks.json").is_file());
        let project_outdated = match (project_installed, &proj_dir, &self.package_files) {
            (true, Some(dst), Some(src_files)) => {
                collect_files(dst).ok().as_ref() != Some(src_files)
            }
            (true, Some(dst), None) => self
                .package
                .as_deref()
                .is_some_and(|src| !dirs_equal(src, dst)),
            _ => false,
        };
        let affects_project = match &proj_dir {
            Some(d) => vec![d.display().to_string()],
            None => vec![".agents/plugins/aigit-agent/".into()],
        };

        HostInspection {
            host: Host::Agy,
            program: self.program.clone(),
            package: self.package.clone(),
            searched_packages: self.searched_packages.clone(),
            project_installed,
            project_outdated,
            local_installed: false,
            global_installed: self.global_installed,
            global_disabled: self.global_disabled,
            dsh_installed_profiles: Vec::new(),
            dsh_missing_profiles: Vec::new(),
            affects_project,
            affects_global: self.affects_global.clone(),
            note: None,
        }
    }
}

pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    repo_root: Option<&Path>,
) -> HostInspection {
    let global = AgyGlobal::probe(program, package, searched_packages, repo_root);
    global.inspect_dir(repo_root)
}

fn query_global(program: &Path, plugins_dir: &Path, repo_root: Option<&Path>) -> (bool, bool) {
    let cwd = repo_root.unwrap_or_else(|| Path::new("."));
    if let Ok(out) = run_host_cmd(program, cwd, &["plugin", "list", "--json"])
        && out.success
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(out.stdout.trim())
    {
        for item in items {
            if item["name"].as_str() == Some(PLUGIN_NAME) {
                let enabled = item["enabled"].as_bool().unwrap_or(true);
                return (enabled, !enabled);
            }
        }
        return (false, false);
    }
    let dir = plugins_dir.join(PLUGIN_NAME);
    let exists = dir.join("plugin.json").is_file() && dir.join("hooks.json").is_file();
    (exists, false)
}

pub fn install(
    program: &Path,
    pkg_dir: &Path,
    repo_root: Option<&Path>,
    cwd: &Path,
    global: bool,
) -> Result<(bool, Option<String>)> {
    if !global {
        let root = repo_root.ok_or_else(|| {
            Error::new(
                "bare_repo",
                "裸仓库没有工作目录，无法安装项目级 agy 插件；请加 --global 或 --skip agent",
            )
        })?;
        let dst = project_dir(root);
        if dst.exists() && dirs_equal(pkg_dir, &dst) {
            return Ok((false, None));
        }
        sync_dir(pkg_dir, &dst)?;
        return Ok((true, None));
    }
    let pkg = pkg_dir.to_string_lossy().into_owned();
    let out = run_host_cmd(program, cwd, &["plugin", "install", &pkg])?;
    if !out.success {
        return Err(Error::new(
            "host_install",
            format_host_failure("agy", "plugin install", &out),
        ));
    }
    Ok((true, None))
}

pub fn remove(program: &Path, repo_root: Option<&Path>, cwd: &Path, global: bool) -> Result<bool> {
    if !global {
        let Some(root) = repo_root else {
            return Ok(false);
        };
        return remove_project(root);
    }
    let out = run_host_cmd(program, cwd, &["plugin", "uninstall", PLUGIN_NAME])?;
    if !out.success {
        return Err(Error::new(
            "host_remove",
            format_host_failure("agy", "plugin uninstall", &out),
        ));
    }
    Ok(true)
}

/// 删除项目级 `.agents/plugins/aigit-agent/`，并在 `.agents/plugins` 变空时顺手清理。
pub fn remove_project(repo_root: &Path) -> Result<bool> {
    let dst = project_dir(repo_root);
    if !dst.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dst)
        .map_err(|e| Error::new("io", format!("删除 {} 失败：{e}", dst.display())))?;
    if let Some(plugins_dir) = dst.parent()
        && is_dir_empty(plugins_dir)
        && fs::remove_dir(plugins_dir).is_ok()
        && let Some(agents_dir) = plugins_dir.parent()
        && is_dir_empty(agents_dir)
    {
        let _ = fs::remove_dir(agents_dir);
    }
    Ok(true)
}

fn is_dir_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut it| it.next().is_none())
}

fn sync_dir(src: &Path, dst: &Path) -> Result<()> {
    if dst.exists() {
        fs::remove_dir_all(dst)
            .map_err(|e| Error::new("io", format!("更新 {} 失败：{e}", dst.display())))?;
    }
    copy_recursive(src, dst)
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)
        .map_err(|e| Error::new("io", format!("创建目录 {} 失败：{e}", dst.display())))?;
    for entry in fs::read_dir(src)
        .map_err(|e| Error::new("io", format!("读取目录 {} 失败：{e}", src.display())))?
    {
        let entry = entry?;
        let name = entry.file_name();
        let from = entry.path();
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| {
                Error::new(
                    "io",
                    format!("复制 {} 到 {} 失败：{e}", from.display(), to.display()),
                )
            })?;
        }
    }
    Ok(())
}

fn dirs_equal(a: &Path, b: &Path) -> bool {
    let (Ok(fa), Ok(fb)) = (collect_files(a), collect_files(b)) else {
        return false;
    };
    fa == fb
}

fn collect_files(root: &Path) -> std::io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut out = BTreeMap::new();
    collect_files_rec(root, root, &mut out)?;
    Ok(out)
}

fn collect_files_rec(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_files_rec(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.insert(rel.to_path_buf(), fs::read(&path)?);
        }
    }
    Ok(())
}
