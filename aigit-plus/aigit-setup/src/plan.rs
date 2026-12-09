//! `aigit setup` 与 `--dry-run` 的步骤规划与顺序执行（遇错即停、不回滚、可重跑补齐）。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::hosts::{self, HostInspection};
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use std::path::PathBuf;

/// `aigit setup` 的参数。
pub struct SetupOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub global: bool,
    pub dry_run: bool,
    pub main_branch: Option<String>,
}

enum Action {
    Init { main_branch: Option<String> },
    SaveConfig,
    UninstallPlugin(Plugin),
    InstallPlugin(Plugin),
    InstallHost(Box<HostInspection>),
}

struct PlannedStep {
    record: StepRecord,
    action: Option<Action>,
    disclose_global: bool,
}

/// 规划并执行（或仅预览 `--dry-run`）一次 `aigit setup`。
pub fn run_setup(opts: &SetupOpts, emit: &mut dyn FnMut(&str)) -> Result<RunReport> {
    let mut ctx = RepoContext::inspect(&opts.start)?;
    let saved = SavedConfig::load(ctx.git.as_ref())?;
    let resolved = config::resolve(
        &saved,
        opts.role,
        opts.only.as_deref(),
        opts.skip.as_deref(),
    )?;
    let mode = if opts.dry_run {
        RunMode::DryRun
    } else {
        RunMode::Setup
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());
    let plan = build_setup_plan(&ctx, &resolved, opts, &mut report.notices)?;

    if opts.dry_run {
        finish_dry_run(&mut report, plan);
        return Ok(report);
    }
    execute_setup_plan(&mut ctx, &resolved, opts, plan, &mut report, emit);
    Ok(report)
}

fn build_setup_plan(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    notices: &mut Vec<String>,
) -> Result<Vec<PlannedStep>> {
    let mut steps = Vec::new();
    let center = repo::inspect_center(ctx);
    let init_step = make_init_step(&center, opts.main_branch.as_deref());

    // client/server 含 upstream 时，先检查 upstream 前置条件（如缺少 remote），
    // 防止在无远端的 client 仓库里先建中心或装一半插件。
    let upstream_first =
        cfg.plugins.contains(&Plugin::Upstream) && matches!(cfg.role, Role::Client | Role::Server);

    if upstream_first {
        let up_insp = plugins::inspect_plugin(ctx, Plugin::Upstream, cfg.role)?;
        if let Some(blocker) = upstream_prereq_blocker(&up_insp) {
            steps.push(blocker);
            append_remaining_placeholders(ctx, cfg, opts, &mut steps, true);
            return Ok(steps);
        }
        steps.push(init_step);
        steps.push(make_plugin_install_step(&up_insp, cfg.role));
        steps.push(make_config_step(cfg));
    } else {
        steps.push(init_step);
        steps.push(make_config_step(cfg));
    }

    if let Some(git) = &ctx.git {
        for &stale in &cfg.stale_plugins {
            if plugins::is_installed_any(git, stale)? {
                steps.push(make_stale_uninstall_step(stale));
            }
        }
    }

    for &plugin in &cfg.plugins {
        if upstream_first && plugin == Plugin::Upstream {
            continue;
        }
        let insp = plugins::inspect_plugin(ctx, plugin, cfg.role)?;
        steps.push(make_plugin_install_step(&insp, cfg.role));
    }

    if cfg.plugins.contains(&Plugin::Agent) {
        add_host_install_steps(ctx, cfg, opts.global, &mut steps, notices);
    }
    Ok(steps)
}

fn append_remaining_placeholders(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    steps: &mut Vec<PlannedStep>,
    skip_upstream: bool,
) {
    for &plugin in &cfg.plugins {
        if skip_upstream && plugin == Plugin::Upstream {
            continue;
        }
        let name = plugin.as_str();
        let rec = StepRecord::simple(
            format!("plugin:{name}"),
            "plugin_install",
            name,
            StepStatus::NotRun,
            plugins::install_command_label(plugin, cfg.role),
        );
        steps.push(PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        });
    }
    if cfg.plugins.contains(&Plugin::Agent) {
        let mut ignored = Vec::new();
        add_host_install_steps(ctx, cfg, opts.global, steps, &mut ignored);
        for s in steps.iter_mut().filter(|s| s.record.kind == "host_install") {
            s.record.status = StepStatus::NotRun;
            s.action = None;
        }
    }
}

fn upstream_prereq_blocker(insp: &PluginInspection) -> Option<PlannedStep> {
    if !insp.on_path {
        return None;
    }
    let problem = insp.problem.as_ref()?;
    if !problem.contains("aigit-upstream.remote") {
        return None;
    }
    let (code, role) = if problem.contains("服务器仓库不能再接上游") {
        ("role_conflict", Role::Server)
    } else {
        ("no_remote", Role::Client)
    };
    let rec = StepRecord::simple(
        "plugin:upstream",
        "plugin_install",
        "upstream",
        StepStatus::Blocked,
        plugins::install_command_label(Plugin::Upstream, role),
    )
    .with_error(Some(code.into()), Some(problem.clone()), insp.hint.clone());
    Some(PlannedStep {
        record: rec,
        action: Some(Action::InstallPlugin(Plugin::Upstream)),
        disclose_global: false,
    })
}

fn make_init_step(center: &repo::CenterState, main_branch: Option<&str>) -> PlannedStep {
    let command = match main_branch {
        Some(b) => format!("aigit init --main {b}"),
        None => "aigit init".into(),
    };
    if center.initialized {
        let rec = StepRecord::simple("init", "init", "center", StepStatus::Skip, command)
            .with_note(Some("中心已存在，跳过".into()));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    let blocked = repo::find_aigit_on_path().is_none()
        && std::env::var_os("AIGIT_EXE")
            .filter(|v| !v.is_empty())
            .is_none();
    let rec = StepRecord::simple(
        "init",
        "init",
        "center",
        if blocked {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        command,
    )
    .with_affects(vec![".git/aigit/".into(), ".git/hooks/".into()])
    .with_error(
        blocked.then(|| "aigit_not_found".into()),
        blocked.then(|| "PATH 上找不到程序 aigit".into()),
        blocked.then(|| "请先安装 aigit 并将其 bin 目录加入 PATH".into()),
    );
    PlannedStep {
        record: rec,
        action: Some(Action::Init {
            main_branch: main_branch.map(str::to_string),
        }),
        disclose_global: false,
    }
}

fn make_config_step(cfg: &ResolvedConfig) -> PlannedStep {
    let cmd = format!("git config --local aigit-setup.role {}", cfg.role.as_str());
    if !cfg.config_changed {
        let rec = StepRecord::simple("config", "config", "aigit-setup.*", StepStatus::Skip, cmd)
            .with_note(Some("配置与当前一致，跳过".into()));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    let rec = StepRecord::simple(
        "config",
        "config",
        "aigit-setup.*",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![".git/config (aigit-setup.*)".into()]);
    PlannedStep {
        record: rec,
        action: Some(Action::SaveConfig),
        disclose_global: false,
    }
}

fn make_stale_uninstall_step(plugin: Plugin) -> PlannedStep {
    let name = plugin.as_str();
    let rec = StepRecord::simple(
        format!("uninstall:{name}"),
        "plugin_uninstall",
        name,
        StepStatus::Planned,
        plugins::uninstall_command_label(plugin),
    )
    .with_affects(vec![".git/config".into()])
    .with_note(Some("新配置不再包含此插件，自动撤掉登记".into()));
    PlannedStep {
        record: rec,
        action: Some(Action::UninstallPlugin(plugin)),
        disclose_global: false,
    }
}

fn make_plugin_install_step(insp: &PluginInspection, role: Role) -> PlannedStep {
    let name = insp.plugin.as_str();
    let command = plugins::install_command_label(insp.plugin, role);
    if insp.registered && insp.on_path && !insp.needs_reinstall && !insp.needs_upstream_reset {
        let rec = StepRecord::simple(
            format!("plugin:{name}"),
            "plugin_install",
            name,
            StepStatus::Skip,
            command,
        )
        .with_note(Some("已装好，跳过".into()));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    let blocked = !insp.on_path
        || insp
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("已被其他驱动占用") || p.contains("aigit-upstream.remote"));
    let err_code = if !insp.on_path {
        Some("plugin_not_found".into())
    } else if blocked {
        Some("config".into())
    } else {
        None
    };
    let note = if insp.plugin == Plugin::Web && !blocked {
        Some("aigit-web 无 install 子命令，登记到 aigit.status".into())
    } else if insp.needs_upstream_reset {
        Some("切换角色前先撤掉旧的 upstream 登记".into())
    } else {
        None
    };
    let rec = StepRecord::simple(
        format!("plugin:{name}"),
        "plugin_install",
        name,
        if blocked {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        command,
    )
    .with_affects(vec![".git/config".into()])
    .with_note(note)
    .with_error(
        err_code,
        blocked.then(|| insp.problem.clone()).flatten(),
        blocked.then(|| insp.hint.clone()).flatten(),
    );
    PlannedStep {
        record: rec,
        action: Some(Action::InstallPlugin(insp.plugin)),
        disclose_global: false,
    }
}

fn add_host_install_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    steps: &mut Vec<PlannedStep>,
    notices: &mut Vec<String>,
) {
    let detected = hosts::detect_all(ctx.project_dir(), &cfg.dsh_profiles);
    if detected.is_empty() {
        notices.push(
            "未在 PATH 上发现已安装的 agent 宿主（claude、codex、agy、dsh），跳过宿主 hook 安装（装好宿主后重跑 aigit setup 即可补上）"
                .into(),
        );
        return;
    }
    for insp in detected {
        steps.push(make_host_install_step(ctx, insp, global));
    }
}

fn make_host_install_step(ctx: &RepoContext, insp: HostInspection, global: bool) -> PlannedStep {
    let name = insp.host.as_str();
    let affects = insp.affects(global);
    if !global && !insp.host.supports_project() {
        let (cmd, note) = if insp.global_installed {
            (
                "已装在用户全局",
                format!("已在 {} 生效，跳过", affects.join("、")),
            )
        } else {
            (
                "仅支持用户全局安装",
                format!(
                    "默认不改全局文件 {}；如需接入请运行 aigit setup --global",
                    affects.join("、")
                ),
            )
        };
        let rec = StepRecord::simple(
            format!("host:{name}"),
            "host_install",
            name,
            StepStatus::Skip,
            cmd,
        )
        .with_affects(affects)
        .with_note(Some(note));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    if insp.is_ready(global) {
        let scope_label = if global { "用户全局" } else { "本仓库" };
        let rec = StepRecord::simple(
            format!("host:{name}"),
            "host_install",
            name,
            StepStatus::Skip,
            insp.install_command_label(global),
        )
        .with_affects(affects)
        .with_note(Some(format!("已在{scope_label}装好，跳过")));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    let missing_pkg = insp.package.is_none();
    let bare_block = !global && ctx.bare;
    let blocked = missing_pkg || bare_block;
    let (err_code, msg, hint) = host_blocker_reason(name, &insp, missing_pkg, bare_block);
    let note = if insp.project_outdated && !global {
        Some("仓库内插件包与当前版本不一致，更新覆盖".into())
    } else {
        insp.note.clone()
    };
    let rec = StepRecord::simple(
        format!("host:{name}"),
        "host_install",
        name,
        if blocked {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        insp.install_command_label(global),
    )
    .with_affects(affects)
    .with_note(note)
    .with_error(err_code, msg, hint);
    PlannedStep {
        record: rec,
        action: Some(Action::InstallHost(Box::new(insp))),
        disclose_global: global,
    }
}

fn host_blocker_reason(
    name: &str,
    insp: &HostInspection,
    missing_pkg: bool,
    bare_block: bool,
) -> (Option<String>, Option<String>, Option<String>) {
    if missing_pkg {
        let tried = insp
            .searched_packages
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("、");
        (
            Some("host_package_not_found".into()),
            Some(format!("找不到 {name} 的宿主插件包（已查找：{tried}）")),
            Some("请使用包含 hosts/ 目录的完整安装包，或在 aigit 源码仓库中运行".into()),
        )
    } else if bare_block {
        (
            Some("bare_repo".into()),
            Some(format!("裸仓库没有工作目录，无法安装项目级 {name} hook")),
            Some("请加 --global 安装到用户全局，或加 --skip agent".into()),
        )
    } else {
        (None, None, None)
    }
}

fn finish_dry_run(report: &mut RunReport, plan: Vec<PlannedStep>) {
    for p in plan {
        if p.record.status == StepStatus::Blocked && report.ok {
            report.mark_failed(
                p.record.id.clone(),
                p.record.error.as_deref().unwrap_or("blocked"),
                p.record
                    .message
                    .clone()
                    .unwrap_or_else(|| "前置条件不满足".into()),
                p.record.hint.clone(),
            );
        }
        report.steps.push(p.record);
    }
}

fn execute_setup_plan(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    plan: Vec<PlannedStep>,
    report: &mut RunReport,
    emit: &mut dyn FnMut(&str),
) {
    let mut stopped = false;
    for planned in plan {
        let mut rec = planned.record;
        if stopped {
            rec.status = StepStatus::NotRun;
            report.steps.push(rec);
            continue;
        }
        let Some(action) = planned.action else {
            report.steps.push(rec);
            continue;
        };
        if planned.disclose_global && !rec.affects.is_empty() {
            emit(&format!(
                "即将修改用户全局配置（{}）：{}",
                rec.target,
                rec.affects.join("、")
            ));
        }
        match run_one_action(ctx, cfg, opts, action) {
            Ok((changed, note)) => {
                rec.status = StepStatus::Done;
                rec.changed = changed;
                if note.is_some() {
                    rec.note = note;
                }
                report.changed |= changed;
            }
            Err((e, hint)) => {
                let code = e.code;
                let msg = e.message;
                rec.status = StepStatus::Failed;
                rec.error = Some(code.into());
                rec.message = Some(msg.clone());
                rec.hint = hint.clone();
                report.mark_failed(rec.id.clone(), code, msg, hint);
                stopped = true;
            }
        }
        report.steps.push(rec);
    }
}

fn run_one_action(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    action: Action,
) -> std::result::Result<(bool, Option<String>), (Error, Option<String>)> {
    match action {
        Action::Init { main_branch } => {
            repo::run_init(&opts.start, main_branch.as_deref())
                .map_err(|e| (e.clone(), hint_for_error(e.code, None, cfg.role)))?;
            *ctx = RepoContext::inspect(&opts.start).map_err(|e| (e, None))?;
            Ok((true, None))
        }
        Action::SaveConfig => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = config::save(git, cfg).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::UninstallPlugin(plugin) => {
            let out = plugins::uninstall_plugin(ctx, plugin)
                .map_err(|e| (e.clone(), hint_for_error(e.code, Some(plugin), cfg.role)))?;
            Ok((out.changed, out.note))
        }
        Action::InstallPlugin(plugin) => {
            let insp = plugins::inspect_plugin(ctx, plugin, cfg.role).map_err(|e| (e, None))?;
            let out = plugins::install_plugin(ctx, plugin, cfg.role, &insp).map_err(|e| {
                let hint = insp
                    .hint
                    .clone()
                    .or_else(|| hint_for_error(e.code, Some(plugin), cfg.role));
                (e, hint)
            })?;
            Ok((out.changed, out.note))
        }
        Action::InstallHost(insp) => {
            let host_name = insp.host.as_str();
            hosts::install_host(&insp, ctx.project_dir(), ctx.aigit_cwd(), opts.global).map_err(
                |e| {
                    let hint = match e.code {
                        "host_package_not_found" => Some(
                            "请使用包含 hosts/ 目录的完整安装包，或在 aigit 源码仓库中运行".into(),
                        ),
                        "bare_repo" => {
                            Some("请加 --global 安装到用户全局，或加 --skip agent".into())
                        }
                        _ => Some(format!(
                            "请检查 {host_name} CLI 状态，修好后重跑 aigit setup 即可从这步继续"
                        )),
                    };
                    (e, hint)
                },
            )
        }
    }
}
