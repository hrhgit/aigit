//! `aigit setup --check`：只读检查中心、插件登记与 PATH、宿主 hook（含所有本机工作目录）、
//! 新建目录事件钩子、版本一致性（`--version --json`）与未配测试命令提示。

use crate::Result;
use crate::check_paths::{ExcludeCheck, PathCheck, UnclaimedFile, check_paths};
use crate::config::{self, Plugin, Role, SavedConfig};
use crate::ext_hosts::HostNotice;
use crate::generated::{self, GeneratedCheck};
use crate::main_hook::{self, MainHookCheck};
use crate::multi;
use crate::notices::{self, HostSummary};
use crate::on_event;
use crate::parallel::map_parallel;
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, CenterState, RepoContext};
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;

pub use crate::versions::{
    ProgramVersion, VersionMismatch, VersionStatus, VersionSummary, parse_version_json,
    probe_binary_version,
};
use crate::versions::{probe_aigit_version, probe_setup_version, summarize_versions};

/// `--check` 的参数。
pub struct CheckOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub no_only: bool,
    pub no_skip: bool,
    pub global: bool,
    /// `--host <id>`：只检查这一家额外宿主。
    pub host: Option<String>,
}

/// 单个插件的检查项（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct PluginCheck {
    pub name: String,
    pub program: String,
    pub on_path: bool,
    pub path: Option<String>,
    pub registered: bool,
    pub missing_points: Vec<String>,
    pub version: Option<String>,
    pub version_status: VersionStatus,
    pub ok: bool,
    pub problem: Option<String>,
    pub hint: Option<String>,
    /// 这个环境装不上它的原因，不算出错。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
}

/// 单个工作目录的宿主 hook 检查结果。
#[derive(Debug, Clone, Serialize)]
pub struct HostDirCheck {
    pub dir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub active_scopes: Vec<&'static str>,
    pub installed: bool,
    pub outdated: bool,
    pub ok: bool,
}

/// 单个宿主的检查项（固定 JSON 字段，新增 `dirs` 与 `missing_dirs`）。
#[derive(Debug, Clone, Serialize)]
pub struct HostCheck {
    pub name: String,
    pub program: String,
    pub package: Option<String>,
    pub supports_project: bool,
    pub installed: bool,
    pub scope: Option<String>,
    /// 探测到的启用范围。多目录时取并集，单个目录以 dirs 为准。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub active_scopes: Vec<&'static str>,
    pub ok: bool,
    pub note: Option<String>,
    pub problem: Option<String>,
    pub hint: Option<String>,
    /// Host-provided manual actions or follow-up instructions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<HostNotice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<HostDirCheck>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_dirs: Vec<String>,
    /// 通过 host setup v1 检查的外部宿主，含随包适配器。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
}

/// `--check` 的完整只读检查报告。
#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub mode: &'static str,
    pub role: Role,
    pub configured_role: Option<Role>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<Plugin>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<Plugin>>,
    pub global: bool,
    pub center: CenterState,
    /// 主检出钩子（`post-commit`）核查结果；健康时省略，与 `aigit status` 一致。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_hook: Option<MainHookCheck>,
    pub plugins: Vec<PluginCheck>,
    pub hosts: Vec<HostCheck>,
    pub versions: VersionSummary,
    pub problems: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir_hook_registered: Option<bool>,
    #[serde(skip)]
    pub(crate) dir_hook_problem: Option<String>,
    #[serde(skip)]
    pub(crate) dir_hook_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedCheck>,
    /// `info/exclude` 标记块是否与路径计划一致（项目级、非裸仓库且管 `agent` 时才有）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<ExcludeCheck>,
    /// 没被生成物清单认领的宿主文件（卸载和回收都不会删）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unclaimed: Vec<UnclaimedFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_summary: Option<HostSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

/// 执行只读检查，绝不修改仓库或全局配置。
pub fn run_check(opts: &CheckOpts) -> Result<CheckReport> {
    if let Some(id) = &opts.host {
        return crate::check_extra::run_check_single(&opts.start, id, opts.global);
    }
    let ctx = RepoContext::inspect(&opts.start)?;
    let saved = SavedConfig::load_repo(&ctx, None)?;
    let resolved = config::resolve_at(
        &saved,
        opts.role,
        config::FilterArgs {
            only: opts.only.as_deref(),
            skip: opts.skip.as_deref(),
            no_only: opts.no_only,
            no_skip: opts.no_skip,
        },
        Some(&ctx.start),
    )?;

    let center = repo::inspect_center(&ctx);
    let mut problems = Vec::new();
    let mut notices = Vec::new();
    if !center.ok {
        problems.push(
            center
                .problem
                .clone()
                .unwrap_or_else(|| "aigit 中心未就绪".into()),
        );
    }
    if center.initialized
        && let Some(step) = crate::settings::adopt::step(&ctx, None)?
        && step.record.status == crate::steps::StepStatus::Planned
    {
        problems.push("本机还没用上主干现在的仓库设置，请重跑 aigit setup".into());
    }

    problems.extend(crate::settings::plugins::missing_text(&resolved.missing));

    let main_hook = if center.initialized {
        let check = main_hook::inspect(&ctx)?.into_check();
        if let Some(ref mh) = check
            && !mh.ok
        {
            problems.push(format!("主检出钩子（{}）：{}", mh.state, mh.why));
        }
        check
    } else {
        None
    };

    let aigit_ver = probe_aigit_version();
    if !aigit_ver.on_path {
        problems.push("PATH 上找不到程序 aigit".into());
    }
    let setup_ver = probe_setup_version(ctx.git.as_ref(), &ctx.start)?;

    let (plugin_checks, plugin_versions, test_status) =
        check_plugins(&ctx, &resolved, center.initialized, &mut problems)?;
    if let Some(n) = notices::unconfigured_test_notice(test_status.as_ref(), ctx.project_dir()) {
        notices.push(n);
    }

    let HostBundle {
        hosts: host_checks,
        dir_hook_registered,
        dir_hook_problem,
        dir_hook_hint,
        generated,
        host_summary,
        paths,
    } = check_hosts_and_dir_hook(&ctx, &resolved, opts.global, &mut problems, &mut notices)?;

    let versions = summarize_versions(aigit_ver, setup_ver, plugin_versions);
    if !versions.consistent {
        for m in &versions.mismatches {
            problems.push(format!(
                "{} 版本（{}）与预期版本（{}）不一致",
                m.program, m.version, m.expected
            ));
        }
    }

    let ok = center.ok
        && resolved.missing.is_empty()
        && main_hook.as_ref().is_none_or(|m| m.ok)
        && versions.aigit.on_path
        && versions.consistent
        && dir_hook_registered.unwrap_or(true)
        && generated.as_ref().is_none_or(|g| g.ok)
        && paths.exclude.as_ref().is_none_or(|e| e.ok)
        && plugin_checks.iter().all(|p| p.ok)
        && host_checks.iter().all(|h| h.ok);

    Ok(CheckReport {
        ok,
        mode: "check",
        role: resolved.role,
        configured_role: saved.role,
        only: resolved.only,
        skip: resolved.skip,
        global: opts.global,
        center,
        main_hook,
        plugins: plugin_checks,
        hosts: host_checks,
        versions,
        problems,
        dir_hook_registered,
        dir_hook_problem,
        dir_hook_hint,
        generated,
        exclude: paths.exclude,
        unclaimed: paths.unclaimed,
        host_summary,
        notices,
    })
}

fn check_plugins(
    ctx: &RepoContext,
    resolved: &config::ResolvedConfig,
    center_initialized: bool,
    problems: &mut Vec<String>,
) -> Result<(Vec<PluginCheck>, Vec<ProgramVersion>, Option<Value>)> {
    let probed: Vec<Result<(PluginInspection, ProgramVersion)>> =
        map_parallel(&resolved.plugins, |&plugin| {
            let insp = plugins::inspect_plugin(ctx, plugin)?;
            let ver = probe_binary_version(plugin.program_name(), insp.path.as_deref())
                .with_package_version(insp.package_version.clone());
            Ok((insp, ver))
        });
    let mut plugin_checks = Vec::with_capacity(probed.len() + 1);
    let mut plugin_versions = Vec::with_capacity(probed.len() + 1);
    let mut test_status: Option<Value> = None;
    for item in probed {
        let (insp, ver) = item?;
        if insp.plugin == Plugin::Test {
            test_status = insp.status.clone();
        }
        let check = build_plugin_check(&insp, &ver, resolved);
        if !check.ok
            && let Some(p) = &check.problem
        {
            problems.push(format!("{}：{p}", check.name));
        }
        plugin_versions.push(ver);
        plugin_checks.push(check);
    }
    if let Some((multi_check, multi_ver)) =
        multi::check_multi_if_configured(ctx, center_initialized)?
    {
        if !multi_check.ok
            && let Some(p) = &multi_check.problem
        {
            problems.push(format!("{}：{p}", multi_check.name));
        }
        plugin_versions.push(multi_ver);
        plugin_checks.push(multi_check);
    }
    Ok((plugin_checks, plugin_versions, test_status))
}

struct HostBundle {
    hosts: Vec<HostCheck>,
    dir_hook_registered: Option<bool>,
    dir_hook_problem: Option<String>,
    dir_hook_hint: Option<String>,
    generated: Option<GeneratedCheck>,
    host_summary: Option<HostSummary>,
    paths: PathCheck,
}

fn check_hosts_and_dir_hook(
    ctx: &RepoContext,
    resolved: &config::ResolvedConfig,
    global: bool,
    problems: &mut Vec<String>,
    notices: &mut Vec<String>,
) -> Result<HostBundle> {
    let no_paths = || PathCheck {
        exclude: None,
        unclaimed: Vec::new(),
    };
    let (dir_hook_registered, dir_hook_problem, dir_hook_hint) = check_dir_hook(ctx, problems)?;
    if !resolved.plugins.contains(&Plugin::Agent) {
        let generated_check = check_generated(ctx, false, notices)?;
        return Ok(HostBundle {
            hosts: Vec::new(),
            dir_hook_registered,
            dir_hook_problem,
            dir_hook_hint,
            generated: generated_check,
            host_summary: None,
            paths: no_paths(),
        });
    }
    let workdirs = repo::list_workdirs(ctx);
    let host_checks = crate::ext_hosts_steps::check(ctx, &workdirs, global, None, notices)?;
    crate::check_extra::note_problems(&host_checks, problems);
    let generated_check = check_generated(ctx, !global && !ctx.bare, notices)?;
    let mut summary = HostSummary::default();
    crate::check_extra::add_to_summary(&host_checks, &mut summary);
    if ctx.git.is_some() && (global || !workdirs.is_empty()) {
        summary.include_missing_bundled();
    }
    let host_summary = Some(summary);
    let paths = if global {
        no_paths()
    } else {
        check_paths(ctx, &workdirs, problems, notices)?
    };
    Ok(HostBundle {
        hosts: host_checks,
        dir_hook_registered,
        dir_hook_problem,
        dir_hook_hint,
        generated: generated_check,
        host_summary,
        paths,
    })
}

fn check_generated(
    ctx: &RepoContext,
    include_clean: bool,
    notices: &mut Vec<String>,
) -> Result<Option<GeneratedCheck>> {
    let Some(git) = ctx.git.as_ref().filter(|_| !ctx.bare) else {
        return Ok(None);
    };
    let gc = generated::check(Some(git), include_clean)?;
    if let Some(ref c) = gc {
        if let Some(note) = generated::legacy_notice(&c.legacy_managed) {
            notices.push(note);
        }
        if let Some(note) = generated::unowned_note(&c.unowned) {
            notices.push(note);
        }
    }
    Ok(gc)
}

/// 非裸仓库时核对 `setup` 自己的 `dir_connected` 钩子点与 `aigit.setup.program` 是否有效且一致。
fn check_dir_hook(
    ctx: &RepoContext,
    problems: &mut Vec<String>,
) -> Result<(Option<bool>, Option<String>, Option<String>)> {
    if ctx.bare {
        return Ok((None, None, None));
    }
    let Some(git) = &ctx.git else {
        let detail = on_event::register_keys_text();
        let msg = format!("aigit-setup 未完整登记（{detail}；新建工作目录不会自动接入宿主 hook）");
        problems.push(msg.clone());
        return Ok((
            Some(false),
            Some(msg),
            Some("运行 aigit setup 自动登记".into()),
        ));
    };
    let reg = on_event::inspect_registration(git)?;
    if reg.ok() {
        return Ok((Some(true), None, None));
    }
    let (msg, hint) = reg.problem_and_hint().unwrap_or_else(|| {
        (
            format!(
                "aigit-setup 未完整登记（{}；新建工作目录不会自动接入宿主 hook）",
                on_event::register_keys_text()
            ),
            "运行 aigit setup 自动登记".into(),
        )
    });
    problems.push(msg.clone());
    Ok((Some(false), Some(msg), Some(hint)))
}

fn build_plugin_check(
    insp: &PluginInspection,
    ver: &ProgramVersion,
    resolved: &config::ResolvedConfig,
) -> PluginCheck {
    let ok = insp.on_path
        && (insp.registered || insp.unsupported.is_some())
        && !insp.needs_reinstall
        && !insp.blocked_custom;
    let hint = if ok {
        None
    } else if insp.on_path && !insp.needs_reinstall && !insp.blocked_custom && !insp.registered {
        Some(missing_plugin_hint(insp.plugin, resolved))
    } else {
        insp.hint.clone()
    };
    PluginCheck {
        name: insp.plugin.as_str().into(),
        program: insp.program.into(),
        on_path: insp.on_path,
        path: insp.path.as_ref().map(|p| p.display().to_string()),
        registered: insp.registered,
        missing_points: insp.missing_points.clone(),
        version: ver.version.clone(),
        version_status: ver.status,
        ok,
        problem: (!ok).then(|| insp.problem.clone()).flatten(),
        hint,
        unsupported: insp.unsupported.clone(),
    }
}

fn missing_plugin_hint(plugin: Plugin, resolved: &config::ResolvedConfig) -> String {
    if let Some(only) = &resolved.only {
        let rest: Vec<&str> = only
            .iter()
            .copied()
            .filter(|&p| p != plugin)
            .map(Plugin::as_str)
            .collect();
        if rest.is_empty() {
            return "运行 aigit setup 补齐；不想要就运行 aigit setup --remove".into();
        }
        return format!(
            "运行 aigit setup 补齐；不想要就运行 aigit setup --only {}",
            rest.join(",")
        );
    }
    let mut skips: Vec<&str> = resolved
        .skip
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|p| p.as_str())
        .collect();
    if !skips.contains(&plugin.as_str()) {
        skips.push(plugin.as_str());
    }
    format!(
        "运行 aigit setup 补齐；不想要就运行 aigit setup --skip {}",
        skips.join(",")
    )
}
