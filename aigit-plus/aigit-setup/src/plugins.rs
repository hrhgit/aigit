//! 各内置插件的只读检查、安装和卸载：统一经 `install` / `uninstall` / `status --json`
//! （顶层 `installed` 布尔字段）与插件来往，不为单个插件开特例。

use crate::config::Plugin;
use crate::installed::PackageVersion;
use crate::program;
use crate::repo::{RepoContext, extract_error_message, map_error_code};
use crate::{Error, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::path::PathBuf;

/// 单个插件的只读检查结果。
#[derive(Debug, Clone)]
pub struct PluginInspection {
    pub plugin: Plugin,
    pub program: &'static str,
    pub on_path: bool,
    pub path: Option<PathBuf>,
    pub(crate) package_version: Option<PackageVersion>,
    pub registered: bool,
    pub missing_points: Vec<String>,
    pub needs_reinstall: bool,
    pub blocked_custom: bool,
    pub refresh_note: Option<String>,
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

/// Only an explicit repair declaration affects setup. Ordinary runtime alarms
/// (for example, undelivered notes) do not require reinstalling a plugin.
pub(crate) fn repair_notice(status: &Value) -> Option<&str> {
    let alarm = status["alarms"]
        .as_array()?
        .iter()
        .find(|a| a["repair"] == "install")?;
    Some(alarm["text"].as_str().unwrap_or("插件状态需要修复"))
}

/// 安装该插件时会调用的命令说明（给人看和 `--dry-run` 用）。
pub fn install_command_label(plugin: Plugin) -> String {
    if plugin.command_only() {
        return format!("登记 {}", plugin.program_name());
    }
    match plugin {
        Plugin::Agent => "aigit agent install".into(),
        Plugin::Crosscheck => "aigit crosscheck install".into(),
        Plugin::Bigfile => "aigit bigfile install".into(),
        Plugin::Mergedriver => "aigit mergedriver install".into(),
        Plugin::Test => "aigit test install".into(),
        Plugin::Web => "aigit web install".into(),
        plugin => format!("aigit {} install", plugin.as_str()),
    }
}

/// 卸载该插件时会调用的命令说明。
pub fn uninstall_command_label(plugin: Plugin) -> String {
    if plugin.command_only() {
        return format!("撤销登记 {}", plugin.program_name());
    }
    match plugin {
        Plugin::Agent => "aigit agent uninstall".into(),
        Plugin::Crosscheck => "aigit crosscheck uninstall".into(),
        Plugin::Bigfile => "aigit bigfile uninstall".into(),
        Plugin::Mergedriver => "aigit mergedriver uninstall".into(),
        Plugin::Test => "aigit test uninstall".into(),
        Plugin::Web => "aigit web uninstall".into(),
        plugin => format!("aigit {} uninstall", plugin.as_str()),
    }
}

/// 只读检查一个插件在当前仓库的安装与程序登记状态：统一调
/// `aigit <插件> status --json` 读顶层 `installed`（插件只读 `status` 不会写盘）。
pub fn inspect_plugin(ctx: &RepoContext, plugin: Plugin) -> Result<PluginInspection> {
    inspect_plugin_for(ctx, plugin, false)
}

/// 同 [`inspect_plugin`]，`repair` 为真时允许把“失效的本地标准名 `.program`”规划为自动修复。
pub fn inspect_plugin_for(
    ctx: &RepoContext,
    plugin: Plugin,
    repair: bool,
) -> Result<PluginInspection> {
    let program = plugin.program_name();
    let res = program::resolve_at(ctx.git.as_ref(), plugin.as_str(), Some(&ctx.start))?;
    let repairable = repair && res.is_repairable_broken_local();
    let on_path = res.can_run() || repairable;
    let blocked_custom = res.is_blocked_custom() && !repairable;
    let (problem, hint) = if repairable {
        (None, None)
    } else {
        match res.problem_and_hint() {
            Some((p, h)) => (Some(p), Some(h)),
            None => (None, None),
        }
    };
    let refresh_note = if repairable {
        Some(format!(
            "将清除失效的本地 aigit.{}.program 并重新登记当前安装路径",
            plugin.as_str()
        ))
    } else {
        res.refresh_note()
    };
    let mut insp = PluginInspection {
        plugin,
        program,
        on_path,
        path: res.effective.clone(),
        package_version: res.effective_package_version(),
        registered: false,
        missing_points: Vec::new(),
        needs_reinstall: res.needs_refresh() || repairable,
        blocked_custom,
        refresh_note,
        problem,
        hint,
        status: None,
    };
    if ctx.git.is_none() {
        return Ok(insp);
    }

    if on_path && !insp.needs_reinstall && !insp.blocked_custom && plugin.command_only() {
        insp.registered = res.effective.is_some();
    } else if on_path && !insp.needs_reinstall && !insp.blocked_custom {
        match query_status(ctx, plugin) {
            StatusQuery::Ok(val) => {
                insp.registered = val["installed"] == true;
                if let Some(missing) = val["registration"]["missing"].as_array() {
                    insp.missing_points = missing
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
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

    // The old installation cannot diagnose the incoming program's state format.
    if res.needs_refresh() && on_path && !plugin.command_only() {
        let out = res.run_plugin(ctx.aigit_cwd(), &["status", "--json"])?;
        insp.status = serde_json::from_slice(&out.stdout).ok();
    }
    if let Some(notice) = insp.status.as_ref().and_then(repair_notice) {
        insp.needs_reinstall = true;
        insp.problem = Some(notice.to_owned());
        insp.hint = Some("运行 aigit setup --repair".into());
        insp.refresh_note = Some(notice.to_owned());
    }
    if !insp.registered && insp.problem.is_none() {
        let partial = insp
            .status
            .as_ref()
            .is_some_and(|v| v["registration"]["any"] == true);
        if partial && !insp.missing_points.is_empty() {
            insp.problem = Some(format!(
                "登记不全（缺少 {}）",
                insp.missing_points.join("、")
            ));
        } else {
            insp.problem = Some("尚未安装".into());
        }
        insp.hint = Some(format!(
            "运行 aigit setup 补齐；不想要就运行 aigit setup --skip {}",
            plugin.as_str()
        ));
    }
    Ok(insp)
}

/// 查询某个插件现在是否已安装（供 `--remove` 与角色切换清理用）：
/// 统一走 `aigit <插件> status --json` 的顶层 `installed`；仅在登记失效或二进制缺失时退回查通用登记点，
/// 防止程序已被删时静默跳过卸载提示。
pub fn is_installed_any(ctx: &RepoContext, plugin: Plugin) -> Result<bool> {
    let Some(git) = &ctx.git else {
        return Ok(false);
    };
    if plugin.command_only() {
        return Ok(git
            .config_local(&format!("aigit.{}.registered", plugin.as_str()))?
            .is_some());
    }
    let res = program::resolve_at(Some(git), plugin.as_str(), Some(&ctx.start))?;
    if res.is_healthy_binding() {
        match query_status(ctx, plugin) {
            StatusQuery::Ok(val) => {
                if val["installed"] == true || val["registration"]["any"] == true {
                    return Ok(true);
                }
            }
            StatusQuery::NotInitialized => return Ok(false),
            StatusQuery::Failed(_) => {}
        }
    }
    let name = plugin.as_str();
    Ok(has_point(git, "aigit.onEvent", name)?
        || has_point(git, "aigit.status", name)?
        || has_point(git, "aigit.preLand", name)?)
}

/// 查询单个插件的 `status --json`（只读）。
pub fn query_plugin_status(ctx: &RepoContext, plugin: Plugin) -> Option<Value> {
    let git = ctx.git.as_ref()?;
    let res = program::resolve_at(Some(git), plugin.as_str(), Some(&ctx.start)).ok()?;
    if !res.is_healthy_binding() {
        return None;
    }
    match query_status(ctx, plugin) {
        StatusQuery::Ok(v) => Some(v),
        StatusQuery::NotInitialized | StatusQuery::Failed(_) => None,
    }
}

/// 执行单个插件的安装：统一调 `aigit <插件> install --json`。
pub fn install_plugin(ctx: &RepoContext, plugin: Plugin) -> Result<PluginActionOutcome> {
    install_plugin_for(ctx, plugin, false)
}

/// 同 [`install_plugin`]，`repair` 为真时先清除失效的本地标准名 `.program` 登记再重装。
pub fn install_plugin_for(
    ctx: &RepoContext,
    plugin: Plugin,
    repair: bool,
) -> Result<PluginActionOutcome> {
    let insp = inspect_plugin_for(ctx, plugin, repair)?;
    install_inspected(ctx, &insp, repair)
}

pub(crate) fn install_inspected(
    ctx: &RepoContext,
    insp: &PluginInspection,
    repair: bool,
) -> Result<PluginActionOutcome> {
    let plugin = insp.plugin;
    let mut cleared = false;
    if repair {
        let res = program::resolve_at(ctx.git.as_ref(), plugin.as_str(), Some(&ctx.start))?;
        cleared = res.clear_repairable_local(ctx.git.as_ref())?;
    }
    let repair_state = repair && insp.status.as_ref().and_then(repair_notice).is_some();
    let mut out = change_plugin(ctx, plugin, "install", repair_state)?;
    out.changed |= cleared;
    Ok(out)
}

pub fn uninstall_plugin(ctx: &RepoContext, plugin: Plugin) -> Result<PluginActionOutcome> {
    change_plugin(ctx, plugin, "uninstall", false)
}

fn change_plugin(
    ctx: &RepoContext,
    plugin: Plugin,
    action: &str,
    repair_state: bool,
) -> Result<PluginActionOutcome> {
    let res = program::resolve_at(ctx.git.as_ref(), plugin.as_str(), Some(&ctx.start))?;
    if plugin.command_only() {
        let changed = match (action, ctx.git.as_ref()) {
            ("install", git) => res.commit_install(git)?,
            (_, Some(git)) => {
                git.unset_local_config(&format!("aigit.{}.registered", plugin.as_str()))?
            }
            (_, None) => false,
        };
        return Ok(PluginActionOutcome {
            changed,
            note: None,
        });
    }
    let mut args = vec![action, "--json"];
    if repair_state {
        args.push("--repair");
    }
    let out = res.run_plugin(ctx.aigit_cwd(), &args)?;
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if !out.status.success() || val["ok"] != true {
        let code = map_error_code(val["error"].as_str());
        let fallback = format!("{} {action} 失败", res.program);
        return Err(Error::new(
            code,
            extract_error_message(&val, &out.stderr, &fallback),
        ));
    }
    let refreshed = action == "install" && res.commit_install(ctx.git.as_ref())?;
    Ok(PluginActionOutcome {
        changed: refreshed || val["changed"] == true,
        note: val["preserved"]
            .as_array()
            .filter(|paths| !paths.is_empty())
            .map(|paths| {
                let locations = paths.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                format!("旧状态已移到 {}", locations.join("、"))
            }),
    })
}

enum StatusQuery {
    Ok(Value),
    NotInitialized,
    Failed(String),
}

fn query_status(ctx: &RepoContext, plugin: Plugin) -> StatusQuery {
    let args = [plugin.as_str(), "status", "--json"];
    let mut command = aigit::command(ctx.aigit_cwd());
    let resolution = match program::resolve_at(ctx.git.as_ref(), plugin.as_str(), Some(&ctx.start))
    {
        Ok(resolution) => resolution,
        Err(error) => return StatusQuery::Failed(error.message),
    };
    if let Err(error) = resolution.prepare(&mut command) {
        return StatusQuery::Failed(error.message);
    }
    command.args(args);
    let Some(out) = aigit::output(&mut command, None) else {
        return StatusQuery::Failed("无法运行 aigit：请确认 aigit 在 PATH 中".into());
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if (out.status.success() && val["ok"] == true) || repair_notice(&val).is_some() {
        return StatusQuery::Ok(val);
    }
    if matches!(val["error"].as_str(), Some("not_aigit" | "not_initialized")) {
        return StatusQuery::NotInitialized;
    }
    let fallback = format!("aigit {} status 失败", plugin.as_str());
    StatusQuery::Failed(extract_error_message(&val, &out.stderr, &fallback))
}

fn has_point(git: &Git, key: &str, name: &str) -> Result<bool> {
    Ok(git.config_all(key)?.iter().any(|v| v.trim() == name))
}
