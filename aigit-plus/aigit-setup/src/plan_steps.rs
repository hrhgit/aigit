//! `aigit setup` 各步骤的纯规划构造器（init、config、插件、dir_connected 钩子、exclude 与多目录宿主 hook）。

use crate::Result;
use crate::config::{Plugin, ResolvedConfig};
use crate::exclude;
use crate::generated;
use crate::hosts::{self, HostInspection, HostReport};
use crate::on_event;
use crate::plan::{Action, PlannedStep};
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, RepoContext};
use crate::steps::{StepRecord, StepStatus};
use std::path::PathBuf;

pub(crate) use crate::owned_step::make_owned_step;

pub(crate) fn append_stale_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    steps: &mut Vec<PlannedStep>,
) -> Result<()> {
    let Some(git) = &ctx.git else {
        return Ok(());
    };
    if cfg.stale_plugins.contains(&Plugin::Agent) && !cfg.plugins.contains(&Plugin::Agent) {
        if on_event::is_registered_any(git)? {
            let rec = StepRecord::simple(
                "uninstall:setup-on-event",
                "setup_hook_uninstall",
                "setup",
                StepStatus::Planned,
                on_event::register_command(false),
            )
            .with_affects(vec![".git/config".into()])
            .with_note(Some("不再管理 agent，撤掉新建目录事件钩子".into()));
            steps.push(PlannedStep {
                record: rec,
                action: Some(Action::UnregisterDirHook),
                disclose_global: false,
            });
        }
        let plan = exclude::plan(git, ctx.project_dir(), &[])?;
        if plan.has_block && !plan.up_to_date {
            let rec = StepRecord::simple(
                "uninstall:exclude",
                "exclude_remove",
                "info/exclude",
                StepStatus::Planned,
                "从 info/exclude 撤掉本程序的宿主路径",
            )
            .with_affects(vec![plan.path.display().to_string()])
            .with_note(plan.note());
            steps.push(PlannedStep {
                record: rec,
                action: Some(Action::ApplyExclude(Vec::new())),
                disclose_global: false,
            });
        }
        if !generated::managed_patterns(git)?.is_empty() {
            let rec = StepRecord::simple(
                "uninstall:generated",
                "generated_remove",
                generated::KEY_GENERATED,
                StepStatus::Planned,
                "从 aigit.generated 撤掉本程序写入的宿主 hook 条目",
            )
            .with_affects(vec![".git/config (aigit.generated)".into()]);
            steps.push(PlannedStep {
                record: rec,
                action: Some(Action::RemoveGenerated),
                disclose_global: false,
            });
        }
    }
    for &stale in &cfg.stale_plugins {
        if plugins::is_installed_any(ctx, stale)? {
            steps.push(make_stale_uninstall_step(stale));
        }
    }
    Ok(())
}

pub(crate) fn make_dir_hook_step(ctx: &RepoContext) -> Result<PlannedStep> {
    let cmd = on_event::register_command(true);
    let registered = match &ctx.git {
        Some(git) => on_event::is_registered(git)?,
        None => false,
    };
    if registered {
        let rec = StepRecord::simple(
            "setup:on-event",
            "setup_hook",
            "setup",
            StepStatus::Skip,
            cmd,
        )
        .with_note(Some("已登记，跳过".into()));
        return Ok(PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        });
    }
    let rec = StepRecord::simple(
        "setup:on-event",
        "setup_hook",
        "setup",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![".git/config".into()])
    .with_note(Some(
        "监听 dir_connected，新工作目录自动接入项目级宿主 hook".into(),
    ));
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::RegisterDirHook),
        disclose_global: false,
    })
}

/// `exclude` 步骤：只为 `roots`（路径计划里的宿主生成物）写精确行；预演列出要保护的已有文件。
pub(crate) fn make_exclude_step(ctx: &RepoContext, roots: Vec<String>) -> Result<PlannedStep> {
    let cmd = if roots.is_empty() {
        "info/exclude：没有要忽略的宿主生成物".to_string()
    } else {
        format!("写入 info/exclude（{}）", roots.join("、"))
    };
    let Some(git) = &ctx.git else {
        let rec = StepRecord::simple(
            "exclude",
            "exclude",
            "info/exclude",
            StepStatus::Planned,
            cmd,
        )
        .with_affects(vec![".git/info/exclude".into()]);
        return Ok(PlannedStep {
            record: rec,
            action: Some(Action::ApplyExclude(roots)),
            disclose_global: false,
        });
    };
    let plan = exclude::plan(git, ctx.project_dir(), &roots)?;
    if plan.up_to_date {
        let note = plan.note().unwrap_or_else(|| {
            if plan.lines.is_empty() {
                "没有要写的忽略规则，跳过".into()
            } else {
                "已写入，跳过".into()
            }
        });
        let rec = StepRecord::simple("exclude", "exclude", "info/exclude", StepStatus::Skip, cmd)
            .with_affects(vec![plan.path.display().to_string()])
            .with_note(Some(note));
        return Ok(PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        });
    }
    let rec = StepRecord::simple(
        "exclude",
        "exclude",
        "info/exclude",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![plan.path.display().to_string()])
    .with_note(plan.note());
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::ApplyExclude(roots)),
        disclose_global: false,
    })
}

pub(crate) fn make_generated_step(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    scan: &[HostReport],
) -> Result<Option<PlannedStep>> {
    let desired = generated::desired_patterns_from_scan(ctx, &cfg.plugins, scan, false);
    if desired.is_empty() {
        return Ok(None);
    }
    let cmd = format!("写入 aigit.generated（{}）", desired.join("、"));
    let Some(git) = &ctx.git else {
        let rec = StepRecord::simple(
            "generated",
            "generated",
            generated::KEY_GENERATED,
            StepStatus::Planned,
            cmd,
        )
        .with_affects(vec![".git/config (aigit.generated)".into()]);
        return Ok(Some(PlannedStep {
            record: rec,
            action: Some(Action::ApplyGenerated(desired)),
            disclose_global: false,
        }));
    };
    let insp = generated::inspect(git, &desired)?;
    if insp.up_to_date {
        let rec = StepRecord::simple(
            "generated",
            "generated",
            generated::KEY_GENERATED,
            StepStatus::Skip,
            cmd,
        )
        .with_affects(vec![".git/config (aigit.generated)".into()])
        .with_note(Some("已写入，跳过".into()));
        return Ok(Some(PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        }));
    }
    let rec = StepRecord::simple(
        "generated",
        "generated",
        generated::KEY_GENERATED,
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![".git/config (aigit.generated)".into()]);
    Ok(Some(PlannedStep {
        record: rec,
        action: Some(Action::ApplyGenerated(desired)),
        disclose_global: false,
    }))
}

pub(crate) fn make_init_step(
    center: &repo::CenterState,
    precheck: &repo::InitPrecheck,
    main_branch: Option<&str>,
) -> PlannedStep {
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
    let mut affects = Vec::new();
    if !precheck.git_repo {
        affects.push(".git/".into());
    }
    affects.push(".git/aigit/".into());
    affects.push(".git/hooks/".into());
    let note = if !precheck.git_repo {
        Some("当前目录不是 git 仓库，将自动新建 git 仓库并创建初始空提交".into())
    } else if !precheck.has_target_commit {
        Some(match &precheck.target_branch {
            Some(b) => format!("分支 {b} 尚无提交，将自动创建初始空提交"),
            None => "当前分支尚无提交，将自动创建初始空提交".into(),
        })
    } else {
        None
    };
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
    .with_affects(affects)
    .with_note(note)
    .with_error(
        blocked.then(|| "aigit_not_found".into()),
        blocked.then(|| "PATH 上找不到程序 aigit".into()),
        blocked.then(|| "请先安装 aigit 并将其 bin 目录加入 PATH".into()),
    );
    PlannedStep {
        record: rec,
        action: Some(Action::Init {
            main_branch: main_branch.map(str::to_string),
            precheck: precheck.clone(),
        }),
        disclose_global: false,
    }
}

pub(crate) fn make_config_step(cfg: &ResolvedConfig) -> PlannedStep {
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

pub(crate) fn make_plugin_install_step(insp: &PluginInspection) -> PlannedStep {
    let name = insp.plugin.as_str();
    let command = plugins::install_command_label(insp.plugin);
    if insp.registered && insp.on_path && !insp.needs_reinstall {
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
    let blocked = !insp.on_path;
    let err_code = blocked.then(|| "plugin_not_found".into());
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

pub(crate) fn add_host_install_steps(
    ctx: &RepoContext,
    workdirs: &[PathBuf],
    scan: &[HostReport],
    global: bool,
    steps: &mut Vec<PlannedStep>,
) {
    let labels = hosts::dir_labels(workdirs);
    for report in scan {
        let Some(probed) = &report.probe else {
            continue;
        };
        let host = report.host;
        if global || !host.supports_project() || workdirs.len() <= 1 {
            let dir = workdirs.first().map(PathBuf::as_path).or(ctx.project_dir());
            let id = format!("host:{}", host.as_str());
            let target = host.as_str().to_string();
            steps.push(make_host_install_step(
                ctx,
                probed.single.clone(),
                dir.map(PathBuf::from),
                id,
                target,
                global,
            ));
            continue;
        }
        for ((idx, dir), insp) in workdirs.iter().enumerate().zip(probed.per_dir.iter()) {
            let label = &labels[idx];
            let (id, target) = if idx == 0 {
                (format!("host:{}", host.as_str()), host.as_str().to_string())
            } else {
                (
                    format!("host:{}:{label}", host.as_str()),
                    format!("{} ({label})", host.as_str()),
                )
            };
            steps.push(make_host_install_step(
                ctx,
                insp.clone(),
                Some(dir.clone()),
                id,
                target,
                false,
            ));
        }
    }
}

fn make_host_install_step(
    ctx: &RepoContext,
    insp: HostInspection,
    target_dir: Option<PathBuf>,
    step_id: String,
    target_label: String,
    global: bool,
) -> PlannedStep {
    let name = insp.host.as_str();
    let affects = insp.affects(global);
    if !global && !insp.host.supports_project() {
        let (cmd, note) = if insp.is_ready(true) {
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
        let rec = StepRecord::simple(step_id, "host_install", target_label, StepStatus::Skip, cmd)
            .with_affects(affects)
            .with_note(Some(note));
        return PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    if insp.is_ready(global) {
        let scope_label = if global || (!insp.project_installed && insp.global_installed) {
            "用户全局"
        } else {
            "本目录"
        };
        let rec = StepRecord::simple(
            step_id,
            "host_install",
            target_label,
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
        step_id,
        "host_install",
        target_label,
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
        action: Some(Action::InstallHost {
            insp: Box::new(insp),
            target_dir,
        }),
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
