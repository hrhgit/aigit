//! `aigit-multi` 插件的探测、状态检查、安装步骤与 `--check` 核对。
//!
//! 只经命令和 JSON 与 `aigit`、`aigit-multi` 来往，不依赖 `aigit-multi` 代码。

use crate::check::PluginCheck;
use crate::installed::PackageVersion;
use crate::plan::{Action, PlannedStep};
use crate::plugins::PluginActionOutcome;
use crate::program;
use crate::repo::{RepoContext, extract_error_message};
use crate::steps::{StepRecord, StepStatus};
use crate::versions::{ProgramVersion, probe_binary_version};
use crate::{Error, Result};
use aigit_plugin_kit::git::{Git, normalize_repo_path};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const KEY_MULTI_REMOTE: &str = "aigit-multi.remote";
pub const MULTI_NAME: &str = "multi";
pub const MULTI_PROGRAM: &str = "aigit-multi";

pub const MULTI_MISSING_MSG: &str =
    "PATH 上找不到程序 aigit-multi：这个安装包没带多机插件，请换成带多机插件的包重装";
pub const MULTI_MISSING_HINT: &str =
    "默认的包都带着。自己打包时去掉 --without-multi，装好后再重跑同一条命令";

#[derive(clap::Args, Clone, Default)]
pub struct Options {
    /// 仅共用主干，首次同步起就只推主干
    #[arg(long, requires = "remote")]
    main_only: bool,
    /// 共享现状单和插件结论，停用草稿同步
    #[arg(long, requires = "remote", conflicts_with = "main_only")]
    no_drafts: bool,
    /// 共享现状单和草稿，适用于从仅主干切换
    #[arg(long, requires="remote",conflicts_with_all=["main_only","no_drafts"])]
    drafts: bool,
    /// 增加只拉来源，可重复（先用 git remote add 登记）
    #[arg(long, requires = "remote", conflicts_with = "main_only")]
    also: Vec<String>,
    /// 监听主远端和各只拉来源的变化通知
    #[arg(long, requires = "remote")]
    notify: bool,
}

impl Options {
    fn args(&self, existing_main_only: bool) -> Vec<String> {
        let mut args = Vec::new();
        if self.main_only || (existing_main_only && !self.no_drafts && !self.drafts) {
            args.push("--main-only".into());
        }
        if self.drafts {
            args.push("--drafts".into());
        }
        if self.no_drafts {
            args.push("--no-drafts".into());
        }
        for source in &self.also {
            args.extend(["--also".to_string(), source.clone()]);
        }
        if self.notify {
            args.push("--notify".into());
        }
        args
    }
}

/// `aigit-multi` 在当前仓库的只读检查结果。
#[derive(Debug, Clone)]
pub struct MultiInspection {
    pub on_path: bool,
    pub main_only: bool,
    pub path: Option<PathBuf>,
    package_version: Option<PackageVersion>,
    pub registered: bool,
    pub remote: Option<String>,
    pub missing_points: Vec<String>,
    pub needs_reinstall: bool,
    pub blocked_custom: bool,
    pub refresh_note: Option<String>,
    pub forgotten: bool,
    pub problem: Option<String>,
    pub hint: Option<String>,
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
    let res = program::resolve_at(ctx.git.as_ref(), MULTI_NAME, Some(&ctx.start))?;
    let on_path = res.can_run();
    let (problem, hint) = if !on_path && !res.is_blocked_custom() {
        (
            Some(MULTI_MISSING_MSG.into()),
            Some(MULTI_MISSING_HINT.into()),
        )
    } else {
        match res.problem_and_hint() {
            Some((p, h)) => (Some(p), Some(h)),
            None => (None, None),
        }
    };
    let mut insp = MultiInspection {
        on_path,
        main_only: false,
        path: res.effective.clone(),
        package_version: res.effective_package_version(),
        registered: false,
        remote: None,
        missing_points: Vec::new(),
        needs_reinstall: res.needs_refresh(),
        blocked_custom: res.is_blocked_custom(),
        refresh_note: res.refresh_note(),
        forgotten: false,
        problem,
        hint,
    };
    let Some(git) = &ctx.git else {
        return Ok(insp);
    };

    insp.main_only = !git.config_bool("aigit-multi.versions", true)?;
    insp.remote = git
        .config(KEY_MULTI_REMOTE)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    collect_missing_points(git, &mut insp)?;

    if on_path && center_initialized && !insp.needs_reinstall && !insp.blocked_custom {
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
    let Some(out) = aigit_plugin_kit::aigit::run(cwd, &[MULTI_NAME, "status", "--json"], None)
    else {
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

fn install_problem(
    insp: &MultiInspection,
    options: &Options,
) -> Option<(&'static str, String, String)> {
    if insp.main_only && !options.also.is_empty() && !options.drafts && !options.no_drafts {
        return Some((
            "config",
            "当前仅共用主干，增加只拉来源需要共享现状单".into(),
            "用 --no-drafts 保留草稿在本机，或用 --drafts 共享草稿".into(),
        ));
    }
    if !insp.on_path || insp.blocked_custom {
        let code = if insp.blocked_custom {
            "config"
        } else {
            "plugin_not_found"
        };
        return Some((
            code,
            insp.problem
                .clone()
                .unwrap_or_else(|| MULTI_MISSING_MSG.into()),
            insp.hint
                .clone()
                .unwrap_or_else(|| MULTI_MISSING_HINT.into()),
        ));
    }
    None
}

/// 构造 `aigit multi install <remote_name>` 规划步骤。
pub(crate) fn make_multi_install_step(
    remote_name: &str,
    insp: &MultiInspection,
    force_resync: bool,
    options: &Options,
) -> PlannedStep {
    let args = options.args(insp.main_only);
    let mut command = format!("aigit multi install {remote_name}");
    for arg in &args {
        command.push(' ');
        command.push_str(arg);
    }
    if let Some((code, msg, hint)) = install_problem(insp, options) {
        let record = StepRecord::simple(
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
        .with_error(Some(code.into()), Some(msg), Some(hint));
        return PlannedStep {
            record,
            action: None,
            disclose_global: false,
        };
    }

    let already_ready = insp.registered
        && insp.remote.as_deref() == Some(remote_name)
        && !insp.needs_reinstall
        && !insp.forgotten
        && !force_resync
        && (!options.main_only || insp.main_only)
        && !options.drafts
        && !options.no_drafts
        && !options.notify
        && options.also.is_empty();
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

    let note = if let Some(refresh) = &insp.refresh_note {
        Some(refresh.clone())
    } else if insp.forgotten {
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
            args,
        }),
        disclose_global: false,
    }
}

/// 执行 `aigit multi install <remote_name> --json`，返回结果与透传提示。
pub fn install_multi(
    ctx: &RepoContext,
    remote_name: &str,
    options: &[String],
) -> std::result::Result<(PluginActionOutcome, Vec<String>), (Error, Option<String>)> {
    let res = program::resolve_at(ctx.git.as_ref(), MULTI_NAME, Some(&ctx.start))
        .map_err(|e| (e, None))?;
    if res.is_blocked_custom() {
        let (msg, hint) = res.problem_and_hint().unwrap_or_else(|| {
            (
                "自定义配置 aigit.multi.program 指向的程序已不存在".into(),
                String::new(),
            )
        });
        return Err((
            Error::new("config", msg),
            (!hint.is_empty()).then_some(hint),
        ));
    }
    if !res.can_run() {
        return Err((
            Error::new("plugin_not_found", MULTI_MISSING_MSG),
            Some(MULTI_MISSING_HINT.into()),
        ));
    }
    announce_before_multi_install(ctx, remote_name, options).map_err(|e| (e, None))?;
    let mut args = vec!["install", remote_name, "--json"];
    args.extend(options.iter().map(String::as_str));
    let out = res
        .run_plugin(ctx.aigit_cwd(), &args)
        .map_err(|e| (e, None))?;
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] == true {
        let refreshed = res
            .commit_install(ctx.git.as_ref())
            .map_err(|e| (e, None))?;
        let changed = refreshed || val["changed"] == true;
        let url = val["url"].as_str().unwrap_or("");
        let mut notices = Vec::new();
        if val["drafts"] == true {
            notices.push(format!(
                "这个仓库里每个工作目录正在做的内容（包括还没提交的）会推到远端 {remote_name}（{url}）。如不想上传未落地版本，请运行 aigit multi install {remote_name} --main-only。"
            ));
            if let Some(site) = val["site"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                notices.push(format!("现状单里会写入本机主机名与仓库路径（{site}）。"));
            }
        } else if let Some(arr) = val["notices"].as_array() {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    notices.push(s.to_string());
                }
            }
        }
        if let Some(secs) = val["github_push_interval"].as_u64() {
            notices.push(format!(
                "远端是 github.com，已将 aigit-multi.pushInterval 设为 {secs} 秒"
            ));
        }
        if val["versions"] == true {
            notices.extend(share_defaults(ctx).map_err(|e| (e, None))?);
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

/// 接上多机后默认共享的几样，和各自打开它的命令。
const SHARED: [(&str, &[&str]); 3] = [
    ("board", &["setup", "--json"]),
    ("message", &["setup", "--json"]),
    ("logs", &["--enable-remote", "--json"]),
];

/// 打开还没选过的共享。选过的（含关掉的）不动，这个安装包没带的跳过，返回要告诉人的话。
fn share_defaults(ctx: &RepoContext) -> Result<Vec<String>> {
    let Some(git) = &ctx.git else {
        return Ok(Vec::new());
    };
    let mut notices = Vec::new();
    for (name, args) in SHARED {
        if git.config(&format!("aigit-multi.fact.{name}"))?.is_some() {
            continue;
        }
        let program = program::resolve_at(Some(git), name, Some(&ctx.start))?;
        if !program.can_run() {
            continue;
        }
        let out = program.run_plugin(ctx.aigit_cwd(), args)?;
        let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        // 仓库统一管设置时由仓库决定，默认就开着。
        if said["error"] == "managed" {
            continue;
        }
        if !out.status.success() || said["ok"] != true {
            let why = extract_error_message(&said, &out.stderr, "没有给出原因");
            notices.push(format!(
                "没打开跨机的 {name}：{why}。之后可运行 aigit {name} {}",
                args[0]
            ));
        }
    }
    Ok(notices)
}

fn announce_before_multi_install(
    ctx: &RepoContext,
    remote_name: &str,
    options: &[String],
) -> Result<()> {
    let Some(git) = &ctx.git else {
        return Ok(());
    };
    let has_option = |name: &str| options.iter().any(|option| option == name);
    let main_only = has_option("--main-only");
    let no_drafts = has_option("--no-drafts");
    let explicit_drafts = has_option("--drafts");
    let versions = if main_only {
        false
    } else if no_drafts || explicit_drafts {
        true
    } else {
        match git.config_bool("aigit-multi.versions", true) {
            Ok(value) => value,
            Err(_) => return Ok(()),
        }
    };
    if !versions {
        return Ok(());
    }
    let drafts = if no_drafts {
        false
    } else if explicit_drafts {
        true
    } else {
        match git.config("aigit-multi.drafts") {
            Ok(value) => !value.is_some_and(|value| value.trim() == "off"),
            Err(_) => return Ok(()),
        }
    };

    let url = git
        .config(&format!("remote.{remote_name}.url"))
        .ok()
        .flatten()
        .unwrap_or_else(|| remote_name.to_string());
    let mut notices = Vec::new();
    if drafts {
        notices.push(format!(
            "这个仓库里每个工作目录正在做的内容（包括还没提交的）会推到远端 {remote_name}（{url}）。如不想上传未落地版本，请运行 aigit multi install {remote_name} --main-only。"
        ));
    }
    let repo_root = ctx.worktree_root.as_deref().unwrap_or(&ctx.start);
    let site = format!(
        "{}:{}",
        aigit_plugin_kit::platform::hostname().unwrap_or_else(|| "unknown".into()),
        normalize_repo_path(repo_root.to_path_buf()).display()
    );
    notices.push(format!("现状单里会写入本机主机名与仓库路径（{site}）。"));

    let mut stderr = std::io::stderr().lock();
    for notice in notices {
        writeln!(stderr, "说明：{notice}")
            .map_err(|e| Error::new("output", format!("无法在多机同步前显示数据共享提示：{e}")))?;
    }
    stderr
        .flush()
        .map_err(|e| Error::new("output", format!("无法在多机同步前显示数据共享提示：{e}")))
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
    let ver = probe_binary_version(MULTI_PROGRAM, insp.path.as_deref())
        .with_package_version(insp.package_version);
    let ok = insp.on_path && insp.registered && !insp.needs_reinstall && !insp.blocked_custom;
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
        unsupported: None,
    };
    Ok(Some((check, ver)))
}

fn has_point(git: &Git, key: &str, name: &str) -> Result<bool> {
    Ok(git.config_all(key)?.iter().any(|v| v.trim() == name))
}
