//! Agent 宿主（`claude`、`codex`、`agy`、`dsh`）的探测、插件包定位、安装、检查和卸载。

pub mod agy;
pub mod batch;
pub mod claude;
pub mod codex;
pub mod dsh;

pub use batch::{HostProbed, HostReport, refresh_touched, scan_all};

use crate::{Error, Result, platform};
pub use aigit_host_kit::Bundled as Host;
use aigit_plugin_kit::{aigit, git};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 已有配置限制安装。来源不明时还要阻止卸载。
#[derive(Debug, Clone, Copy)]
pub struct Protection {
    pub includes_global: bool,
    pub block_removal: bool,
    pub problem: &'static str,
    pub hint: &'static str,
}

/// 单个宿主的只读探测结果。
#[derive(Debug, Clone)]
pub struct HostInspection {
    pub host: Host,
    pub program: PathBuf,
    pub package: Option<PathBuf>,
    pub searched_packages: Vec<PathBuf>,
    pub project_installed: bool,
    pub project_outdated: bool,
    pub protection: Option<Protection>,
    pub local_installed: bool,
    pub global_installed: bool,
    pub global_disabled: bool,
    pub dsh_installed_profiles: Vec<String>,
    pub dsh_missing_profiles: Vec<String>,
    pub affects_project: Vec<String>,
    pub affects_global: Vec<String>,
    pub note: Option<String>,
}

impl HostInspection {
    pub fn protected(&self, global: bool) -> Option<Protection> {
        self.protection.filter(|p| !global || p.includes_global)
    }

    /// 目标作用域下是否已装好（且无过期文件）。
    /// 非 `--global` 时，支持项目级的宿主若已经装在用户全局（且仓库内无过期副本），也算就绪。
    pub fn is_ready(&self, global: bool) -> bool {
        self.active_scope(global).is_some() && (global || !self.project_outdated)
    }

    /// 预演、重跑和新目录自动接入共用同一判断。停用时跳过写入，但检查仍报告未接通。
    pub fn skip_install(&self, global: bool) -> Option<&'static str> {
        if let Some(p) = self.protected(global) {
            return Some(p.problem);
        }
        self.is_ready(global)
            .then(|| match self.active_scope(global) {
                Some("global") => "已在用户全局装好，跳过",
                Some("local") => "已在本目录的本地配置启用，跳过",
                _ => "已在本目录装好，跳过",
            })
    }

    /// 供 `--check` 报告当前已经生效的作用域。
    pub fn active_scope(&self, global: bool) -> Option<&'static str> {
        if self.protected(global).is_some() {
            return None;
        }
        if !global && self.host.supports_project() {
            if self.local_installed {
                return Some("local");
            }
            if self.project_installed {
                return Some("project");
            }
        }
        (self.global_installed && !self.global_disabled).then_some("global")
    }

    pub fn affects(&self, global: bool) -> Vec<String> {
        if global || !self.host.supports_project() {
            self.affects_global.clone()
        } else {
            self.affects_project.clone()
        }
    }

    pub fn install_command_label(&self, global: bool) -> String {
        let pkg = self
            .package
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("<hosts/{}>", self.host.as_str()));
        match (self.host, global) {
            (Host::Claude, false) => {
                format!("claude plugin install aigit-agent --marketplace {pkg} --scope project")
            }
            (Host::Claude, true) => {
                format!("claude plugin install aigit-agent --marketplace {pkg} --scope user")
            }
            (Host::Agy, false) => format!("复制 {pkg} 到 .agents/plugins/aigit-agent/"),
            (Host::Agy, true) => format!("agy plugin install {pkg}"),
            (Host::Codex, _) => {
                format!("codex plugin marketplace add {pkg} && codex plugin add aigit-agent@aigit")
            }
            (Host::Dsh, _) => {
                let profiles = if self.dsh_missing_profiles.is_empty() {
                    "headless,web".to_string()
                } else {
                    self.dsh_missing_profiles.join(",")
                };
                format!("dsh plugin --profile <{profiles}> add {pkg}")
            }
        }
    }

    pub fn remove_command_label(&self, global: bool) -> String {
        match (self.host, global) {
            (Host::Claude, false) => {
                "claude plugin uninstall aigit-agent@aigit --scope project".into()
            }
            (Host::Claude, true) => "claude plugin uninstall aigit-agent@aigit --scope user".into(),
            (Host::Agy, false) => "删除 .agents/plugins/aigit-agent/".into(),
            (Host::Agy, true) => "agy plugin uninstall aigit-agent".into(),
            (Host::Codex, _) => "codex plugin remove aigit-agent@aigit".into(),
            (Host::Dsh, _) => {
                let profiles = if self.dsh_installed_profiles.is_empty() {
                    "headless,web".to_string()
                } else {
                    self.dsh_installed_profiles.join(",")
                };
                format!("dsh plugin --profile <{profiles}> remove aigit-agent")
            }
        }
    }
}

/// 找宿主的插件包目录：
/// 1. 当前程序旁边的 `../hosts/<家>/`（安装包布局，同时兼容符号链接后的真实路径）；
/// 2. 源码仓库里的 `aigit-plus/aigit-agent/hosts/<家>/`（当前仓库或当前程序祖先目录）。
pub fn find_package(
    host: Host,
    repo_root: Option<&Path>,
) -> std::result::Result<PathBuf, Vec<PathBuf>> {
    let mut candidates = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    let name = host.as_str();
    let real = std::env::current_exe()
        .ok()
        .map(|exe| platform::strip_verbatim(std::fs::canonicalize(&exe).unwrap_or(exe)));
    if let Some(root) = real.as_deref().and_then(install_root) {
        // 市场会记住传给它的路径。只有整个安装根目录指向同一份发行包，
        // 才保留 current 入口。单独链接一个程序不能换掉旁边的宿主包。
        let invoked = crate::program::self_exe();
        let stable = invoked.as_deref().and_then(install_root).filter(|p| {
            *p == root
                || std::fs::canonicalize(p).is_ok_and(|dir| platform::strip_verbatim(dir) == root)
        });
        push_unique(stable.unwrap_or(root).join("hosts").join(name));
    }
    if let Some(root) = repo_root.and_then(|p| std::path::absolute(p).ok()) {
        push_unique(
            root.join("aigit-plus")
                .join("aigit-agent")
                .join("hosts")
                .join(name),
        );
    }
    if let Some(exe) = &real {
        add_source_ancestors(exe, name, &mut push_unique);
    }
    let manifest = host.manifest_rel();
    for dir in &candidates {
        if dir.join(manifest).is_file() {
            return Ok(platform::strip_verbatim(dir.clone()));
        }
    }
    Err(candidates)
}

fn install_root(exe: &Path) -> Option<&Path> {
    exe.parent()?.parent()
}

fn add_source_ancestors(exe: &Path, name: &str, push: &mut impl FnMut(PathBuf)) {
    let Some(mut cur) = exe.parent() else {
        return;
    };
    for _ in 0..4 {
        push(
            cur.join("aigit-plus")
                .join("aigit-agent")
                .join("hosts")
                .join(name),
        );
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
}

/// 探测单个指定宿主的状态（不在 PATH 上返回 `None`）。
pub fn inspect_one(
    host: Host,
    repo_root: Option<&Path>,
    dsh_profiles: &[String],
) -> Option<HostInspection> {
    let program = platform::find_program(host.as_str())?;
    let (package, searched_packages) = match find_package(host, repo_root) {
        Ok(p) => (Some(p), Vec::new()),
        Err(searched) => (None, searched),
    };
    let insp = match host {
        Host::Claude => claude::inspect(program, package, searched_packages, repo_root),
        Host::Codex => codex::inspect(program, package, searched_packages, repo_root),
        Host::Agy => agy::inspect(program, package, searched_packages, repo_root),
        Host::Dsh => dsh::inspect(program, package, searched_packages, dsh_profiles),
    };
    Some(insp)
}

/// 探测本机 PATH 上已安装的宿主并检查各自 hook 状态（只读）。
pub fn detect_all(repo_root: Option<&Path>, dsh_profiles: &[String]) -> Vec<HostInspection> {
    Host::ALL
        .into_iter()
        .filter_map(|host| inspect_one(host, repo_root, dsh_profiles))
        .collect()
}

/// 多个工作目录并列展示时的简短标签：目录名唯一时用目录名，重名时用完整路径。
pub fn dir_label(dir: &Path, all: &[PathBuf]) -> String {
    let base = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    if let Some(name) = base {
        let same_name = all
            .iter()
            .filter(|other| {
                other
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == name)
            })
            .count();
        if same_name <= 1 {
            return name;
        }
    }
    dir.display().to_string()
}

/// 批量计算与 `dirs` 一一对应的简短标签（O(N)，避免对每个目录重复遍历 `dirs`）。
pub fn dir_labels(dirs: &[PathBuf]) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(dirs.len());
    for dir in dirs {
        if let Some(name) = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
        {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    dirs.iter()
        .map(|dir| {
            if let Some(name) = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                && counts.get(&name).copied().unwrap_or(0) <= 1
            {
                return name;
            }
            dir.display().to_string()
        })
        .collect()
}

/// 安装一个宿主的 hook。返回是否实际产生改动及可选附注。
pub fn install_host(
    insp: &HostInspection,
    repo_root: Option<&Path>,
    cwd: &Path,
    global: bool,
) -> Result<(bool, Option<String>)> {
    let Some(pkg) = &insp.package else {
        let tried = insp
            .searched_packages
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("、");
        return Err(Error::new(
            "host_package_not_found",
            format!(
                "找不到 {} 的宿主插件包（已查找：{tried}）",
                insp.host.as_str()
            ),
        ));
    };
    match insp.host {
        Host::Claude => claude::install(&insp.program, pkg, repo_root, cwd, global),
        Host::Agy => agy::install(&insp.program, pkg, repo_root, cwd, global),
        Host::Codex => codex::install(&insp.program, pkg, cwd),
        Host::Dsh => dsh::install(&insp.program, pkg, cwd, &insp.dsh_missing_profiles),
    }
}

/// 卸载一个宿主的 hook。返回是否实际产生改动。
pub fn remove_host(
    insp: &HostInspection,
    repo_root: Option<&Path>,
    cwd: &Path,
    global: bool,
) -> Result<bool> {
    match insp.host {
        Host::Claude => claude::remove(&insp.program, repo_root, cwd, global),
        Host::Agy => agy::remove(&insp.program, repo_root, cwd, global),
        Host::Codex => codex::remove(&insp.program, cwd),
        Host::Dsh => dsh::remove(&insp.program, cwd, &insp.dsh_installed_profiles),
    }
}

/// 宿主程序不在 PATH 上但仓库里仍留着项目级 agy 插件目录时的清理。
pub fn has_orphan_agy_project(repo_root: Option<&Path>) -> bool {
    repo_root.is_some_and(|root| agy::project_dir(root).exists())
}

/// 清理仓库里残留的项目级 agy 插件目录（无需 `agy` 二进制；只删清单证明归属的文件）。
pub fn remove_orphan_agy_project(repo_root: &Path) -> Result<bool> {
    agy::remove_project(repo_root).map(|r| r.changed)
}

/// 一条宿主子命令的输出。
pub struct HostOut {
    pub success: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 运行宿主命令：清掉 git 指路变量与 aigit hook 上下文变量，防止带偏宿主进程。
pub fn run_host_cmd(program: &Path, cwd: &Path, args: &[&str]) -> Result<HostOut> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    for var in aigit::HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| Error::new("host_exec", format!("无法运行 {}：{e}", program.display())))?;
    Ok(HostOut {
        success: out.status.success(),
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// 从失败的宿主命令输出里提取可读原因。
pub fn format_host_failure(host: &str, action: &str, out: &HostOut) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(out.stdout.trim())
        && let Some(msg) = v["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .filter(|s| !s.trim().is_empty())
    {
        return format!("{host} {action} 失败：{}", msg.trim());
    }
    let stderr = out.stderr.trim();
    if !stderr.is_empty() {
        return format!("{host} {action} 失败：{stderr}");
    }
    let stdout = out.stdout.trim();
    if !stdout.is_empty() {
        return format!("{host} {action} 失败：{stdout}");
    }
    format!("{host} {action} 失败（退出码 {}）", out.code)
}
