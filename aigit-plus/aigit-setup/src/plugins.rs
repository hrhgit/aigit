//! 各内置插件的只读检查、安装和卸载（只经 `aigit` 命令和 git 配置来往）。

use crate::config::{Plugin, Role};
use crate::repo::{RepoContext, extract_error_message, map_error_code};
use crate::{Error, Result, err, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::path::{Path, PathBuf};

const MERGEDRIVER_NAME: &str = "aigit-mergedriver";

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
        (Plugin::Web, _) => "aigit plugin add web --status",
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
        Plugin::Web => "aigit plugin remove web --status",
    }
}

/// 只读检查一个插件在当前仓库的登记与 PATH 状态。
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
        needs_upstream_reset: false,
        problem: None,
        hint: None,
    };
    if !on_path {
        insp.problem = Some(format!("PATH 上找不到程序 {program}"));
        insp.hint = Some("确认已完整安装 aigit-plus 并且其 bin 目录在 PATH 里".into());
    }
    let Some(git) = &ctx.git else {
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
    match plugin {
        Plugin::Agent | Plugin::Crosscheck | Plugin::Bigfile | Plugin::Test => {
            inspect_event_status_plugin(git, &mut insp)?;
        }
        Plugin::Mergedriver => inspect_mergedriver(git, &mut insp)?,
        Plugin::Upstream => inspect_upstream(git, role, &mut insp)?,
        Plugin::Web => inspect_web(git, &mut insp)?,
    }
    Ok(insp)
}

fn inspect_event_status_plugin(git: &Git, insp: &mut PluginInspection) -> Result<()> {
    let name = insp.plugin.as_str();
    let has_event = has_point(git, "aigit.onEvent", name)?;
    let has_status = has_point(git, "aigit.status", name)?;
    if !has_event {
        insp.missing_points.push("aigit.onEvent".into());
    }
    if !has_status {
        insp.missing_points.push("aigit.status".into());
    }
    insp.registered = insp.missing_points.is_empty();
    check_recorded_program(git, name, insp)?;
    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some(format!(
            "尚未完整登记（缺少 {}）",
            insp.missing_points.join("、")
        ));
        insp.hint = Some("运行 aigit setup 自动补齐".into());
    }
    Ok(())
}

fn inspect_web(git: &Git, insp: &mut PluginInspection) -> Result<()> {
    let has_status = has_point(git, "aigit.status", "web")?;
    if !has_status {
        insp.missing_points.push("aigit.status".into());
    }
    insp.registered = has_status;
    check_recorded_program(git, "web", insp)?;
    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some("尚未登记到 aigit.status".into());
        insp.hint = Some("运行 aigit setup --role server 自动登记".into());
    }
    Ok(())
}

fn inspect_mergedriver(git: &Git, insp: &mut PluginInspection) -> Result<()> {
    let driver_key = format!("merge.{MERGEDRIVER_NAME}.driver");
    let driver = git.config(&driver_key)?.filter(|s| !s.trim().is_empty());
    let default = git
        .config("merge.default")?
        .filter(|s| !s.trim().is_empty());
    if driver.is_none() {
        insp.missing_points.push(driver_key);
    }
    match default.as_deref() {
        Some(MERGEDRIVER_NAME) => {}
        Some(other) => {
            insp.missing_points
                .push("merge.default=aigit-mergedriver".into());
            if insp.problem.is_none() {
                insp.problem = Some(format!("merge.default 已被其他驱动占用（{other}）"));
                insp.hint = Some(
                    "如需改用 aigit-mergedriver，先清除 merge.default；或跳过它：aigit setup --skip mergedriver"
                        .into(),
                );
            }
        }
        None => insp
            .missing_points
            .push("merge.default=aigit-mergedriver".into()),
    }
    insp.registered = insp.missing_points.is_empty();
    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some(format!(
            "合并驱动尚未完整配置（缺少 {}）",
            insp.missing_points.join("、")
        ));
        insp.hint = Some("运行 aigit setup（或 aigit mergedriver install）配置".into());
    }
    Ok(())
}

fn inspect_upstream(git: &Git, role: Role, insp: &mut PluginInspection) -> Result<()> {
    let remote = git
        .config("aigit-upstream.remote")?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let up_role = git
        .config("aigit-upstream.role")?
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let land_here_off = lands_here_disabled(git)?;
    let has_pre = has_point(git, "aigit.preLand", "upstream")?;
    let has_event = has_point(git, "aigit.onEvent", "upstream")?;
    let has_status = has_point(git, "aigit.status", "upstream")?;

    match role {
        Role::Client => inspect_upstream_client(
            git,
            remote.as_deref(),
            up_role.as_deref(),
            land_here_off,
            (has_pre, has_event, has_status),
            insp,
        )?,
        Role::Server => inspect_upstream_server(
            remote.as_deref(),
            up_role.as_deref(),
            land_here_off,
            (has_pre, has_event, has_status),
            insp,
        ),
        Role::Local => {
            insp.problem = Some("local 角色不安装 upstream 插件".into());
            insp.hint = Some("改用 --role client 或 --role server".into());
        }
    }
    insp.registered = insp.missing_points.is_empty() && insp.problem.is_none();
    check_recorded_program(git, "upstream", insp)?;
    if !insp.registered && insp.problem.is_none() {
        insp.problem = Some(format!(
            "upstream 尚未按 {} 角色完整登记（缺少 {}）",
            role.as_str(),
            insp.missing_points.join("、")
        ));
        insp.hint = Some(format!(
            "运行 aigit setup --role {} 自动补齐",
            role.as_str()
        ));
    }
    Ok(())
}

fn inspect_upstream_client(
    git: &Git,
    remote: Option<&str>,
    up_role: Option<&str>,
    land_here_off: bool,
    points: (bool, bool, bool),
    insp: &mut PluginInspection,
) -> Result<()> {
    let (has_pre, has_event, has_status) = points;
    if let Some(rname) = remote {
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
    if up_role == Some("server") {
        insp.needs_upstream_reset = true;
    }
    for (present, label) in [
        (has_pre, "aigit.preLand"),
        (has_event, "aigit.onEvent"),
        (has_status, "aigit.status"),
        (land_here_off, "aigit.landHere=false"),
        (up_role == Some("client"), "aigit-upstream.role=client"),
    ] {
        if !present {
            insp.missing_points.push(label.into());
        }
    }
    Ok(())
}

fn inspect_upstream_server(
    remote: Option<&str>,
    up_role: Option<&str>,
    land_here_off: bool,
    points: (bool, bool, bool),
    insp: &mut PluginInspection,
) {
    let (has_pre, has_event, has_status) = points;
    if let Some(rname) = remote {
        insp.problem = Some(format!(
            "仓库已配置 aigit-upstream.remote={rname}，服务器仓库不能再接上游"
        ));
        insp.hint = Some(
            "如果是客户端请改用 aigit setup --role client；如确为服务器请先清除 aigit-upstream.remote"
                .into(),
        );
    }
    if remote.is_none() && (up_role == Some("client") || land_here_off || has_pre || has_event) {
        insp.needs_upstream_reset = true;
        insp.missing_points
            .push("移除客户端钩子与 aigit.landHere=false".into());
    }
    if !has_status {
        insp.missing_points.push("aigit.status".into());
    }
    if up_role != Some("server") {
        insp.missing_points
            .push("aigit-upstream.role=server".into());
    }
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

/// 检查某个插件在当前仓库是否有任何已装配置或登记（供 `--remove` 与角色切换清理用）。
pub fn is_installed_any(git: &Git, plugin: Plugin) -> Result<bool> {
    let name = plugin.as_str();
    match plugin {
        Plugin::Mergedriver => {
            let driver = git
                .config_local(&format!("merge.{MERGEDRIVER_NAME}.driver"))?
                .is_some();
            let default = git.config_local("merge.default")?.as_deref() == Some(MERGEDRIVER_NAME);
            Ok(driver || default)
        }
        Plugin::Upstream => {
            let has_role = git.config_local("aigit-upstream.role")?.is_some();
            let land_off = lands_here_disabled(git)?;
            Ok(has_role
                || land_off
                || has_point(git, "aigit.preLand", name)?
                || has_point(git, "aigit.onEvent", name)?
                || has_point(git, "aigit.status", name)?)
        }
        Plugin::Web => Ok(has_point(git, "aigit.status", name)?),
        _ => Ok(has_point(git, "aigit.onEvent", name)?
            || has_point(git, "aigit.status", name)?
            || has_point(git, "aigit.preLand", name)?),
    }
}

/// 执行单个插件的安装。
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
    if plugin == Plugin::Web {
        let val = run_aigit_checked(cwd, &["plugin", "add", "web", "--status", "--json"])?;
        return Ok(PluginActionOutcome {
            changed: val["changed"] == true,
            note: Some(
                "aigit-web 没有 install 子命令，已登记到 aigit.status；需要打开总览页时运行 aigit web start"
                    .into(),
            ),
        });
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

/// 执行单个插件的卸载。
pub fn uninstall_plugin(ctx: &RepoContext, plugin: Plugin) -> Result<PluginActionOutcome> {
    let cwd = ctx.aigit_cwd();
    if plugin == Plugin::Web {
        let mut changed = false;
        if platform::find_program("aigit-web").is_some()
            && let Some((true, st)) = aigit::json(cwd, &["web", "status", "--json"])
            && st["running"] == true
        {
            let _ = run_aigit_checked(cwd, &["web", "stop", "--json"])?;
            changed = true;
        }
        let val = run_aigit_checked(cwd, &["plugin", "remove", "web", "--status", "--json"])?;
        changed |= val["changed"] == true;
        return Ok(PluginActionOutcome {
            changed,
            note: None,
        });
    }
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
    let val = run_aigit_checked(cwd, &[plugin.as_str(), "uninstall", "--json"])?;
    Ok(PluginActionOutcome {
        changed: val["changed"] == true,
        note: None,
    })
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

fn lands_here_disabled(git: &Git) -> Result<bool> {
    let v = git.config("aigit.landHere")?;
    Ok(matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("false" | "no" | "off" | "0")
    ))
}
