//! 各内置插件的只读检查、安装和卸载：统一经 `install` / `uninstall` / `status --json`
//! （顶层 `installed` 布尔字段）与插件来往，不为单个插件开特例。

use crate::config::{Plugin, Role};
use crate::repo::{RepoContext, extract_error_message, map_error_code};
use crate::{Error, Result, err, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 单个插件的只读检查结果。
#[derive(Debug, Clone)]
pub struct PluginInspection {
    pub plugin: Plugin,
    pub program: &'static str,
    pub on_path: bool,
    pub path: Option<PathBuf>,
    pub registered: bool,
    pub missing_points: Vec<String>,
    pub needs_reinstall: bool,
    pub needs_upstream_reset: bool,
    pub problem: Option<String>,
    pub hint: Option<String>,
    /// 最近一次 `aigit <插件> status --json` 的原始返回（供后续提示复用，避免重复调用）。
    pub status: Option<Value>,
}

/// 一次插件安装或卸载的结果。
#[derive(Debug, Clone)]
pub struct PluginActionOutcome {
    pub changed: bool,
    pub note: Option<String>,
}

/// 安装该插件时会调用的命令说明（给人看和 `--dry-run` 用）。
pub fn install_command_label(plugin: Plugin, role: Role) -> &'static str {
    match (plugin, role) {
        (Plugin::Upstream, Role::Server) => "aigit upstream install --server",
        (Plugin::Upstream, _) => "aigit upstream install",
        (Plugin::Agent, _) => "aigit agent install",
        (Plugin::Crosscheck, _) => "aigit crosscheck install",
        (Plugin::Bigfile, _) => "aigit bigfile install",
        (Plugin::Mergedriver, _) => "aigit mergedriver install",
        (Plugin::Test, _) => "aigit test install",
        (Plugin::Web, _) => "aigit web install",
    }
}

/// 卸载该插件时会调用的命令说明。
pub fn uninstall_command_label(plugin: Plugin) -> &'static str {
    match plugin {
        Plugin::Upstream => "aigit upstream uninstall",
        Plugin::Agent => "aigit agent uninstall",
        Plugin::Crosscheck => "aigit crosscheck uninstall",
        Plugin::Bigfile => "aigit bigfile uninstall",
        Plugin::Mergedriver => "aigit mergedriver uninstall",
        Plugin::Test => "aigit test uninstall",
        Plugin::Web => "aigit web uninstall",
    }
}

/// 只读检查一个插件在当前仓库的安装与 PATH 状态：中心已就绪时统一调
/// `aigit <插件> status --json` 读顶层 `installed`；未建中心时不调插件 `status`，避免只读检查产生副作用。
pub fn inspect_plugin(
    ctx: &RepoContext,
    plugin: Plugin,
    role: Role,
    center_initialized: bool,
) -> Result<PluginInspection> {
    let program = plugin.program_name();
    let path = platform::find_program(program);
    let on_path = path.is_some();
    let mut insp = PluginInspection {
        plugin,
        program,
        on_path,
        path,
        registered: false,
        missing_points: Vec::new(),
        needs_reinstall: false,
        needs_upstream_reset: false,
        problem: None,
        hint: None,
        status: None,
    };
    if !on_path {
        insp.problem = Some(format!("PATH 上找不到程序 {program}"));
        insp.hint = Some("确认已完整安装 aigit-plus 并且其 bin 目录在 PATH 里".into());
    }
    let Some(git) = &ctx.git else {
        // 过渡：等 connect 任务在 aigit-upstream 里补上无远端校验后删掉这里的代检。
        if plugin == Plugin::Upstream && role == Role::Client && insp.problem.is_none() {
            insp.problem = Some(
                "当前目录还不是 git 仓库，也未配置上游远端（aigit-upstream.remote），不能按 client 角色安装"
                    .into(),
            );
            insp.hint = Some(
                "请先 git clone <服务器地址>（或 git init 后配置远端与 aigit-upstream.remote），再运行 aigit setup --role client"
                    .into(),
            );
        }
        return Ok(insp);
    };

    check_recorded_program(git, plugin.as_str(), &mut insp)?;

    if center_initialized && on_path && !insp.needs_reinstall {
        match query_status(ctx.aigit_cwd(), plugin) {
            StatusQuery::Ok(val) => {
                insp.registered = val["installed"] == true;
                insp.status = Some(val);
            }
            StatusQuery::NotInitialized => {
                insp.registered = false;
            }
            StatusQuery::Failed(msg) => {
                insp.registered = false;
                if insp.problem.is_none() {
                    insp.problem = Some(msg);
                    insp.hint = Some("运行 aigit setup 重新安装或检查插件状态".into());
                }
            }
        }
    }

    // 过渡：aigit-upstream 的无远端校验和角色原地切换留给 connect 任务改，落地后删掉这里的代检。
    if plugin == Plugin::Upstream {
        inspect_upstream_compat(git, role, &mut insp)?;
    }

    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some("尚未安装".into());
        insp.hint = Some("运行 aigit setup 自动补齐".into());
    }
    Ok(insp)
}

/// 过渡：等 connect 任务在 `aigit-upstream` 里补上无远端拒绝与角色原地切换后删除本函数。
fn inspect_upstream_compat(git: &Git, role: Role, insp: &mut PluginInspection) -> Result<()> {
    let remote = git
        .config("aigit-upstream.remote")?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let current_role = insp
        .status
        .as_ref()
        .and_then(|v| v["role"].as_str())
        .filter(|r| matches!(*r, "client" | "server"))
        .map(str::to_string)
        .or_else(|| {
            git.config("aigit-upstream.role")
                .ok()
                .flatten()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        });

    match role {
        Role::Client => {
            if let Some(rname) = remote.as_deref() {
                let url_key = format!("remote.{rname}.url");
                if git
                    .config(&url_key)?
                    .filter(|s| !s.trim().is_empty())
                    .is_none()
                {
                    insp.problem = Some(format!(
                        "aigit-upstream.remote 指着远端 {rname}，但 git 里还没有这个远端（缺少 {url_key}）"
                    ));
                    insp.hint = Some(format!(
                        "先运行 git remote add {rname} <服务器地址>，再重跑 aigit setup --role client"
                    ));
                }
            } else {
                insp.problem =
                    Some("未配置上游远端（aigit-upstream.remote），不能按 client 角色安装".into());
                insp.hint = Some(
                    "先运行 git remote add origin <服务器地址> 和 git config aigit-upstream.remote origin，再重跑 aigit setup --role client"
                        .into(),
                );
            }
            if current_role.as_deref() == Some("server") {
                insp.needs_upstream_reset = true;
            }
        }
        Role::Server => {
            if let Some(rname) = remote.as_deref() {
                insp.problem = Some(format!(
                    "仓库已配置 aigit-upstream.remote={rname}，服务器仓库不能再接上游"
                ));
                insp.hint = Some(
                    "如果是客户端请改用 aigit setup --role client；如确为服务器请先清除 aigit-upstream.remote"
                        .into(),
                );
            }
            if remote.is_none() && current_role.as_deref() == Some("client") {
                insp.needs_upstream_reset = true;
            }
        }
        Role::Local => {
            insp.problem = Some("local 角色不安装 upstream 插件".into());
            insp.hint = Some("改用 --role client 或 --role server".into());
        }
    }

    let role_matches = current_role.as_deref() == Some(role.as_str());
    insp.registered =
        insp.registered && role_matches && !insp.needs_upstream_reset && insp.problem.is_none();
    Ok(())
}

/// 检查 `aigit.<name>.program` 是否指向已失效路径；若失效且 PATH 上已有新程序，标记需要重装修复。
fn check_recorded_program(git: &Git, name: &str, insp: &mut PluginInspection) -> Result<()> {
    let key = format!("aigit.{name}.program");
    if let Some(recorded) = git.config(&key)?.filter(|s| !s.trim().is_empty())
        && !Path::new(&recorded).is_file()
    {
        if insp.on_path {
            insp.needs_reinstall = true;
            if insp.problem.is_none() {
                insp.problem = Some(format!(
                    "配置 {key} 指向的程序已不存在（{recorded}），需要重跑 setup 更新路径"
                ));
                insp.hint = Some("运行 aigit setup 更新登记的程序路径".into());
            }
        } else if insp.problem.is_none() {
            insp.problem = Some(format!("登记的程序路径已不存在：{recorded}"));
            insp.hint = Some("重新安装 aigit-plus 并重跑 aigit setup".into());
        }
    }
    Ok(())
}

/// 查询某个插件现在是否已安装（供 `--remove` 与角色切换清理用）：
/// 统一走 `aigit <插件> status --json` 的顶层 `installed`；仅在二进制缺失时退回查通用登记点，
/// 防止程序已被删时静默跳过卸载提示。
pub fn is_installed_any(ctx: &RepoContext, plugin: Plugin) -> Result<bool> {
    let Some(git) = &ctx.git else {
        return Ok(false);
    };
    if git.data_dir.is_dir() && platform::find_program(plugin.program_name()).is_some() {
        let mut stale = false;
        let key = format!("aigit.{}.program", plugin.as_str());
        if let Some(recorded) = git.config(&key)?.filter(|s| !s.trim().is_empty())
            && !Path::new(&recorded).is_file()
        {
            stale = true;
        }
        if !stale {
            match query_status(ctx.aigit_cwd(), plugin) {
                StatusQuery::Ok(val) => {
                    if val["installed"] == true {
                        return Ok(true);
                    }
                    // 过渡：等 connect 落地后删掉；upstream 半装状态也允许卸载清干净。
                    if plugin == Plugin::Upstream
                        && matches!(val["role"].as_str(), Some("client" | "server"))
                    {
                        return Ok(true);
                    }
                    return Ok(false);
                }
                StatusQuery::NotInitialized => return Ok(false),
                StatusQuery::Failed(_) => {}
            }
        }
    }
    let name = plugin.as_str();
    Ok(has_point(git, "aigit.onEvent", name)?
        || has_point(git, "aigit.status", name)?
        || has_point(git, "aigit.preLand", name)?)
}

/// 查询单个插件的 `status --json`（只读）。
pub fn query_plugin_status(ctx: &RepoContext, plugin: Plugin) -> Option<Value> {
    if ctx.git.is_none() || platform::find_program(plugin.program_name()).is_none() {
        return None;
    }
    match query_status(ctx.aigit_cwd(), plugin) {
        StatusQuery::Ok(v) => Some(v),
        StatusQuery::NotInitialized | StatusQuery::Failed(_) => None,
    }
}

/// 执行单个插件的安装：统一调 `aigit <插件> install [--server] --json`。
pub fn install_plugin(
    ctx: &RepoContext,
    plugin: Plugin,
    role: Role,
    insp: &PluginInspection,
) -> Result<PluginActionOutcome> {
    if !insp.on_path {
        return err(
            "plugin_not_found",
            format!("PATH 上找不到程序 {}", plugin.program_name()),
        );
    }
    let cwd = ctx.aigit_cwd();
    if let Some(git) = &ctx.git {
        clear_stale_recorded_program(git, plugin.as_str())?;
    }
    if plugin == Plugin::Upstream {
        return install_upstream(ctx, role, insp);
    }
    let args = [plugin.as_str(), "install", "--json"];
    let val = run_aigit_checked(cwd, &args)?;
    Ok(PluginActionOutcome {
        changed: val["changed"] == true,
        note: None,
    })
}

/// 过渡：等 connect 任务在 `aigit-upstream` 里补上无远端拒绝与角色原地切换后删掉这里的代检与先卸再装。
fn install_upstream(
    ctx: &RepoContext,
    role: Role,
    insp: &PluginInspection,
) -> Result<PluginActionOutcome> {
    if role == Role::Client
        && let Some(problem) = &insp.problem
        && problem.contains("aigit-upstream.remote")
    {
        return err("no_remote", problem.clone());
    }
    if role == Role::Server
        && let Some(problem) = &insp.problem
        && problem.contains("aigit-upstream.remote")
    {
        return err("role_conflict", problem.clone());
    }
    let cwd = ctx.aigit_cwd();
    let mut changed = false;
    if insp.needs_upstream_reset {
        let _ = run_aigit_checked(cwd, &["upstream", "uninstall", "--json"])?;
        changed = true;
    }
    let args: &[&str] = match role {
        Role::Server => &["upstream", "install", "--server", "--json"],
        Role::Client => &["upstream", "install", "--json"],
        Role::Local => return err("usage", "local 角色不能安装 upstream 插件"),
    };
    let val = run_aigit_checked(cwd, args)?;
    changed |= val["changed"] == true;
    Ok(PluginActionOutcome {
        changed,
        note: None,
    })
}

/// 执行单个插件的卸载：统一调 `aigit <插件> uninstall --json`。
pub fn uninstall_plugin(ctx: &RepoContext, plugin: Plugin) -> Result<PluginActionOutcome> {
    if platform::find_program(plugin.program_name()).is_none() {
        return err(
            "plugin_not_found",
            format!(
                "PATH 上找不到程序 {}，无法运行卸载命令",
                plugin.program_name()
            ),
        );
    }
    if let Some(git) = &ctx.git {
        clear_stale_recorded_program(git, plugin.as_str())?;
    }
    let val = run_aigit_checked(ctx.aigit_cwd(), &[plugin.as_str(), "uninstall", "--json"])?;
    Ok(PluginActionOutcome {
        changed: val["changed"] == true,
        note: None,
    })
}

enum StatusQuery {
    Ok(Value),
    NotInitialized,
    Failed(String),
}

fn query_status(cwd: &Path, plugin: Plugin) -> StatusQuery {
    let args = [plugin.as_str(), "status", "--json"];
    let Some(out) = aigit::run(cwd, &args, None) else {
        return StatusQuery::Failed("无法运行 aigit：请确认 aigit 在 PATH 中".into());
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] == true {
        return StatusQuery::Ok(val);
    }
    if matches!(val["error"].as_str(), Some("not_aigit" | "not_initialized")) {
        return StatusQuery::NotInitialized;
    }
    let fallback = format!("aigit {} status 失败", plugin.as_str());
    StatusQuery::Failed(extract_error_message(&val, &out.stderr, &fallback))
}

/// 若本地 `aigit.<name>.program` 指着已删掉的路径，清掉它以便 `aigit` 从 PATH 找到现存程序。
fn clear_stale_recorded_program(git: &Git, name: &str) -> Result<()> {
    let key = format!("aigit.{name}.program");
    if let Some(recorded) = git.config_local(&key)?.filter(|s| !s.trim().is_empty())
        && !Path::new(&recorded).is_file()
    {
        let _ = git.run(&["config", "--local", "--unset-all", &key]);
    }
    Ok(())
}

fn run_aigit_checked(cwd: &Path, args: &[&str]) -> Result<Value> {
    let Some(out) = aigit::run(cwd, args, None) else {
        return err("aigit_not_found", "无法运行 aigit：请确认 aigit 在 PATH 中");
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] != false {
        return Ok(val);
    }
    let code = map_error_code(val["error"].as_str());
    let fallback = format!("aigit {} 失败", args.join(" "));
    let msg = extract_error_message(&val, &out.stderr, &fallback);
    Err(Error::new(code, msg))
}

fn has_point(git: &Git, key: &str, name: &str) -> Result<bool> {
    Ok(git.config_all(key)?.iter().any(|v| v.trim() == name))
}
