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

/// 只读检查一个插件在当前仓库的安装与 PATH 状态：统一调
/// `aigit <插件> status --json` 读顶层 `installed`（插件只读 `status` 不会写盘）。
pub fn inspect_plugin(ctx: &RepoContext, plugin: Plugin, role: Role) -> Result<PluginInspection> {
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
        problem: None,
        hint: None,
        status: None,
    };
    if !on_path {
        insp.problem = Some(format!("PATH 上找不到程序 {program}"));
        insp.hint = Some("确认已完整安装 aigit-plus 并且其 bin 目录在 PATH 里".into());
    }
    let Some(git) = &ctx.git else {
        return Ok(insp);
    };

    check_recorded_program(git, plugin.as_str(), &mut insp)?;

    if on_path && !insp.needs_reinstall {
        match query_status(ctx.aigit_cwd(), plugin) {
            StatusQuery::Ok(val) => {
                let role_ok = match val["role"].as_str() {
                    Some(r) => r == role.as_str(),
                    None => true,
                };
                insp.registered = val["installed"] == true && role_ok;
                if val["installed"] == true && !role_ok && insp.problem.is_none() {
                    let cur = val["role"].as_str().unwrap_or("");
                    insp.problem = Some(format!("当前角色为 {cur}，目标角色为 {}", role.as_str()));
                    insp.hint = Some(format!(
                        "运行 aigit setup --role {} 直接切换角色",
                        role.as_str()
                    ));
                }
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

    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some("尚未安装".into());
        insp.hint = Some("运行 aigit setup 自动补齐".into());
    }
    Ok(insp)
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
    if platform::find_program(plugin.program_name()).is_some() {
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
    let val = match (plugin, role) {
        (Plugin::Upstream, Role::Server) => {
            run_aigit_checked(cwd, &["upstream", "install", "--server", "--json"])?
        }
        (Plugin::Upstream, Role::Local) => return err("usage", "local 角色不能安装 upstream 插件"),
        _ => run_aigit_checked(cwd, &[plugin.as_str(), "install", "--json"])?,
    };
    Ok(PluginActionOutcome {
        changed: val["changed"] == true,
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
