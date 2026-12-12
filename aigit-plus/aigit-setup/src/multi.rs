//! `aigit-multi` 插件的探测、状态检查、安装步骤与 `--check` 核对。
//!
//! 只经命令和 JSON 与 `aigit`、`aigit-multi` 来往，不依赖 `aigit-multi` 代码。

use crate::check::PluginCheck;
use crate::plan::{Action, PlannedStep};
use crate::plugins::PluginActionOutcome;
use crate::repo::{RepoContext, extract_error_message};
use crate::steps::{StepRecord, StepStatus};
use crate::versions::{ProgramVersion, probe_binary_version};
use crate::{Error, Result, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const KEY_MULTI_REMOTE: &str = "aigit-multi.remote";
pub const MULTI_NAME: &str = "multi";
pub const MULTI_PROGRAM: &str = "aigit-multi";

pub const MULTI_MISSING_MSG: &str =
    "PATH 上找不到程序 aigit-multi：这个安装包没带多机插件，请用带 --with-multi 的包重装";
pub const MULTI_MISSING_HINT: &str =
    "重新打包时加 --with-multi（release/package.sh --with-multi），装好后再重跑同一条命令";

/// `aigit-multi` 在当前仓库的只读检查结果。
#[derive(Debug, Clone)]
pub struct MultiInspection {
    pub on_path: bool,
    pub path: Option<PathBuf>,
    pub registered: bool,
    pub remote: Option<String>,
    pub missing_points: Vec<String>,
    pub needs_reinstall: bool,
    pub forgotten: bool,
    pub problem: Option<String>,
    pub hint: Option<String>,
}

/// 按与内核一致的顺序（`aigit.pluginPath` -> `PATH`）找 `aigit-multi` 程序。
pub fn find_multi_program(ctx: &RepoContext) -> Option<PathBuf> {
    if let Some(git) = &ctx.git {
        let dirs = aigit::plugin_paths(git);
        return aigit::find_plugin_in_dirs(&dirs, MULTI_NAME);
    }
    platform::find_program(MULTI_PROGRAM)
}

/// 当前仓库是否接了多机（配了 `aigit-multi.remote` 或在钩子点登记了 `multi`）。
pub fn is_multi_configured(git: &Git) -> Result<bool> {
    if git
        .config(KEY_MULTI_REMOTE)?
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Ok(true);
    }
    Ok(has_point(git, "aigit.onEvent", MULTI_NAME)? || has_point(git, "aigit.status", MULTI_NAME)?)
}

/// 只读检查 `aigit-multi` 在当前仓库的可用性、登记点与状态（绝不碰远端、绝不写文件）。
pub fn inspect_multi(ctx: &RepoContext, center_initialized: bool) -> Result<MultiInspection> {
    let path = find_multi_program(ctx);
    let on_path = path.is_some();
    let mut insp = MultiInspection {
        on_path,
        path,
        registered: false,
        remote: None,
        missing_points: Vec::new(),
        needs_reinstall: false,
        forgotten: false,
        problem: None,
        hint: None,
    };
    if !on_path {
        insp.problem = Some(MULTI_MISSING_MSG.into());
        insp.hint = Some(MULTI_MISSING_HINT.into());
    }
    let Some(git) = &ctx.git else {
        return Ok(insp);
    };

    insp.remote = git
        .config(KEY_MULTI_REMOTE)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(recorded) = git
        .config("aigit.multi.program")?
        .filter(|s| !s.trim().is_empty())
        && !Path::new(&recorded).is_file()
    {
        if on_path {
            insp.needs_reinstall = true;
            if insp.problem.is_none() {
                insp.problem = Some(format!(
                    "配置 aigit.multi.program 指向的程序已不存在（{recorded}），需要重跑 setup 更新路径"
                ));
                insp.hint = Some("运行 aigit setup --remote <远端> 更新登记的程序路径".into());
            }
        } else if insp.problem.is_none() {
            insp.problem = Some(format!("登记的程序路径已不存在：{recorded}"));
            insp.hint = Some(MULTI_MISSING_HINT.into());
        }
    }

    collect_missing_points(git, &mut insp)?;

    if on_path && center_initialized && !insp.needs_reinstall {
        query_multi_status(ctx.aigit_cwd(), &mut insp);
    } else if !center_initialized {
        insp.registered = insp.missing_points.is_empty();
    }

    if !insp.registered && insp.problem.is_none() {
        let detail = if insp.missing_points.is_empty() {
            "多机同步尚未安装".to_string()
        } else {
            format!(
                "多机同步未完整登记（缺少 {}）",
                insp.missing_points.join("、")
            )
        };
        let remote_hint = insp.remote.as_deref().unwrap_or("<远端>");
        insp.problem = Some(detail);
        insp.hint = Some(format!("运行 aigit setup --remote {remote_hint} 补齐"));
    }
    Ok(insp)
}

fn collect_missing_points(git: &Git, insp: &mut MultiInspection) -> Result<()> {
    if !has_point(git, "aigit.onEvent", MULTI_NAME)? {
        insp.missing_points.push("aigit.onEvent".into());
    }
    if !has_point(git, "aigit.status", MULTI_NAME)? {
        insp.missing_points.push("aigit.status".into());
    }
    if insp.remote.is_none() {
        insp.missing_points.push(KEY_MULTI_REMOTE.into());
    }
    Ok(())
}

fn query_multi_status(cwd: &Path, insp: &mut MultiInspection) {
    let Some(out) = aigit::run(cwd, &[MULTI_NAME, "status", "--json"], None) else {
        insp.registered = false;
        if insp.problem.is_none() {
            insp.problem = Some("无法运行 aigit：请确认 aigit 在 PATH 中".into());
            insp.hint = Some("请先安装 aigit 并将其 bin 目录加入 PATH".into());
        }
        return;
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] == true {
        insp.registered = val["installed"] == true;
        if let Some(r) = val["remote"].as_str().filter(|s| !s.is_empty()) {
            insp.remote = Some(r.to_string());
        }
        insp.forgotten = val["alarms"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|a| a["kind"] == "forgotten"));
        return;
    }
    if matches!(val["error"].as_str(), Some("not_aigit" | "not_initialized")) {
        insp.registered = false;
        return;
    }
    insp.registered = false;
    if insp.problem.is_none() {
        let msg = extract_error_message(&val, &out.stderr, "aigit multi status 失败");
        insp.problem = Some(msg);
        insp.hint = Some("请检查 aigit-multi.* 配置或重跑 aigit setup --remote <远端>".into());
    }
}

/// 构造 `aigit multi install <remote_name>` 规划步骤。
pub(crate) fn make_multi_install_step(
    remote_name: &str,
    insp: &MultiInspection,
    force_resync: bool,
) -> PlannedStep {
    let command = format!("aigit multi install {remote_name}");
    if !insp.on_path {
        let rec = StepRecord::simple(
            MULTI_NAME,
            "plugin_install",
            MULTI_NAME,
            StepStatus::Blocked,
            command,
        )
        .with_affects(vec![
            ".git/config (aigit-multi.*)".into(),
            format!("远端 {remote_name}"),
        ])
        .with_error(
            Some("plugin_not_found".into()),
            Some(MULTI_MISSING_MSG.into()),
            Some(MULTI_MISSING_HINT.into()),
        );
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }

    let already_ready = insp.registered
        && insp.remote.as_deref() == Some(remote_name)
        && !insp.needs_reinstall
        && !insp.forgotten
        && !force_resync;
    if already_ready {
        let rec = StepRecord::simple(
            MULTI_NAME,
            "plugin_install",
            MULTI_NAME,
            StepStatus::Skip,
            command,
        )
        .with_note(Some(format!("已接上远端 {remote_name}，跳过")));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }

    let note = if insp.forgotten {
        Some("本机此前已被注销，将重新接回远端".into())
    } else if insp.registered && insp.remote.as_deref() == Some(remote_name) && force_resync {
        Some("配置或插件有变化，重新同步一次现状单".into())
    } else {
        None
    };
    let rec = StepRecord::simple(
        MULTI_NAME,
        "plugin_install",
        MULTI_NAME,
        StepStatus::Planned,
        command,
    )
    .with_affects(vec![
        ".git/config (aigit-multi.*)".into(),
        format!("远端 {remote_name}"),
    ])
    .with_note(note);
    PlannedStep {
        record: rec,
        action: Some(Action::InstallMulti {
            remote_name: remote_name.to_string(),
        }),
        disclose_global: false,
    }
}

/// 执行 `aigit multi install <remote_name> --json`，返回结果与透传提示。
pub fn install_multi(
    ctx: &RepoContext,
    remote_name: &str,
) -> std::result::Result<(PluginActionOutcome, Vec<String>), (Error, Option<String>)> {
    if find_multi_program(ctx).is_none() {
        return Err((
            Error::new("plugin_not_found", MULTI_MISSING_MSG),
            Some(MULTI_MISSING_HINT.into()),
        ));
    }
    if let Some(git) = &ctx.git {
        clear_stale_multi_program(git).map_err(|e| (e, None))?;
    }
    let Some(out) = aigit::run(
        ctx.aigit_cwd(),
        &[MULTI_NAME, "install", remote_name, "--json"],
        None,
    ) else {
        return Err((
            Error::new("aigit_not_found", "无法运行 aigit：请确认 aigit 在 PATH 中"),
            Some("请先安装 aigit 并将其 bin 目录加入 PATH".into()),
        ));
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] != false {
        let changed = val["changed"] == true;
        let url = val["url"].as_str().unwrap_or("");
        let mut notices = Vec::new();
        if let Some(arr) = val["notices"].as_array() {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let clean = s.strip_prefix("说明：").unwrap_or(s);
                    let clean = clean.replace(
                        "请加 --main-only",
                        &format!("请运行 aigit multi install {remote_name} --main-only"),
                    );
                    notices.push(clean);
                }
            }
        }
        if let Some(secs) = val["github_push_interval"].as_u64() {
            notices.push(format!(
                "远端是 github.com，已将 aigit-multi.pushInterval 设为 {secs} 秒"
            ));
        }
        let note = if url.is_empty() {
            Some(format!("已接上远端 {remote_name}"))
        } else {
            Some(format!("已接上远端 {remote_name}（{url}）"))
        };
        return Ok((PluginActionOutcome { changed, note }, notices));
    }
    let raw_code = val["error"].as_str();
    let code = map_multi_error_code(raw_code);
    let fallback = format!("aigit multi install {remote_name} 失败");
    let msg = extract_error_message(&val, &out.stderr, &fallback);
    let hint = hint_for_multi_error(code, remote_name);
    Err((Error::new(code, msg), hint))
}

fn clear_stale_multi_program(git: &Git) -> Result<()> {
    let key = "aigit.multi.program";
    if let Some(recorded) = git.config_local(key)?.filter(|s| !s.trim().is_empty())
        && !Path::new(&recorded).is_file()
    {
        let _ = git.run(&["config", "--local", "--unset-all", key]);
    }
    Ok(())
}

fn map_multi_error_code(raw: Option<&str>) -> &'static str {
    match raw {
        Some("plugin_not_found") => "plugin_not_found",
        Some("not_initialized") => "not_initialized",
        Some("remote_not_found") => "remote_not_found",
        Some("offline") => "offline",
        Some("auth") => "auth",
        Some("timeout") => "timeout",
        Some("branch_mismatch") => "branch_mismatch",
        Some("unrelated") => "unrelated",
        Some("refs_refused") => "refs_refused",
        Some("busy") => "busy",
        Some("config") => "config",
        Some("usage") => "usage",
        Some("git") => "git",
        _ => "command_failed",
    }
}

fn hint_for_multi_error(code: &str, remote_name: &str) -> Option<String> {
    match code {
        "plugin_not_found" => Some(MULTI_MISSING_HINT.into()),
        "offline" | "timeout" => Some(format!(
            "请检查网络连接和远端 {remote_name} 是否可达，修好后重跑同一条命令"
        )),
        "auth" => Some(format!(
            "请检查远端 {remote_name} 的访问权限、SSH 密钥或凭据，修好后重跑同一条命令"
        )),
        "branch_mismatch" => Some(
            "本机主分支名与远端上的机器不一致，请先按提示切换分支并对齐 aigit.main 后再重跑".into(),
        ),
        "unrelated" => Some("本机与远端没有共同提交，请人工决定留哪一边后再重试".into()),
        "refs_refused" => Some(format!(
            "远端拒收 refs/aigit/*：可换支持自定义引用的远端，或运行 aigit multi install {remote_name} --main-only 仅共用主干"
        )),
        "busy" => Some("另一项多机操作正在进行，请稍后重跑同一条命令".into()),
        _ => Some(format!(
            "修好远端或配置问题后，重跑 aigit setup --remote {remote_name} 即可继续"
        )),
    }
}

/// 供 `aigit setup --check` 调用：仓库接了多机时返回 `multi` 的插件检查与版本信息，没接时返回 `None`。
pub fn check_multi_if_configured(
    ctx: &RepoContext,
    center_initialized: bool,
) -> Result<Option<(PluginCheck, ProgramVersion)>> {
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    if !is_multi_configured(git)? {
        return Ok(None);
    }
    let insp = inspect_multi(ctx, center_initialized)?;
    let ver = probe_binary_version(MULTI_PROGRAM, insp.path.as_deref());
    let ok = insp.on_path && insp.registered && !insp.needs_reinstall;
    let check = PluginCheck {
        name: MULTI_NAME.into(),
        program: MULTI_PROGRAM.into(),
        on_path: insp.on_path,
        path: insp.path.as_ref().map(|p| p.display().to_string()),
        registered: insp.registered,
        missing_points: insp.missing_points,
        version: ver.version.clone(),
        version_status: ver.status,
        ok,
        problem: (!ok).then_some(insp.problem).flatten(),
        hint: (!ok).then_some(insp.hint).flatten(),
    };
    Ok(Some((check, ver)))
}

fn has_point(git: &Git, key: &str, name: &str) -> Result<bool> {
    Ok(git.config_all(key)?.iter().any(|v| v.trim() == name))
}
