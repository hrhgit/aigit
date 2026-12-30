//! `aigit setup` 各步骤的纯规划构造器（init、config、插件、dir_connected 钩子、exclude 与多目录宿主 hook）。

use crate::Result;
use crate::config::{Plugin, ResolvedConfig};
use crate::exclude;
use crate::generated;
use crate::plan::{Action, PlannedStep};
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, RepoContext};
use crate::steps::{StepRecord, StepStatus};

pub(crate) use crate::on_event::make_dir_hook_step;
pub(crate) use crate::owned_step::make_owned_step;

pub(crate) fn append_stale_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    dry_run: bool,
    steps: &mut Vec<PlannedStep>,
) -> Result<()> {
    if ctx.git.is_none() {
        return Ok(());
    }
    if cfg.stale_plugins.contains(&Plugin::Agent) {
        // A filter switch affects this repository only. Global hooks are
        // shared with other repositories and need an explicit removal.
        for removal in crate::remove::agent_removal(ctx, false, dry_run)? {
            steps.push(PlannedStep {
                record: removal.record,
                action: removal.action.map(Action::Remove),
                disclose_global: removal.disclose_global,
            });
        }
    } else if !cfg.plugins.contains(&Plugin::Agent)
        && let Some(step) = make_generated_step(ctx)?
    {
        steps.push(step);
    }
    for &stale in &cfg.stale_plugins {
        if plugins::is_installed_any(ctx, stale)? {
            steps.push(make_stale_uninstall_step(stale));
        }
    }
    Ok(())
}

/// `exclude` 步骤：只为 `roots`（路径计划里的宿主生成物）写精确行；预演列出要保护的已有文件。
pub(crate) fn make_exclude_step(
    ctx: &RepoContext,
    roots: Vec<String>,
    after_repair_adopt: bool,
) -> Result<PlannedStep> {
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
    let needs_apply = !plan.up_to_date || (after_repair_adopt && !plan.skipped.is_empty());
    if !needs_apply {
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
    let note = if plan.up_to_date && after_repair_adopt {
        Some("待补认领纯插件文件后更新 info/exclude".into())
    } else {
        plan.note()
    };
    let rec = StepRecord::simple(
        "exclude",
        "exclude",
        "info/exclude",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![plan.path.display().to_string()])
    .with_note(note);
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::ApplyExclude(roots)),
        disclose_global: false,
    })
}

/// 只读检查旧版 `aigit-setup.generated` 与 `aigit.generated` 中的宿主路径：
/// 只报告并原样保留，绝不自动迁移、写入或清除。
pub(crate) fn make_generated_step(ctx: &RepoContext) -> Result<Option<PlannedStep>> {
    if ctx.bare {
        return Ok(None);
    }
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    let Some((record, will_clear)) = generated::step_record(git)? else {
        return Ok(None);
    };
    Ok(Some(PlannedStep {
        record,
        action: will_clear.then_some(Action::ClearLegacyGenerated),
        disclose_global: false,
    }))
}

pub(crate) fn make_init_step(
    ctx: &RepoContext,
    center: &repo::CenterState,
    main_branch: Option<&str>,
) -> Result<PlannedStep> {
    if center.initialized {
        let refresh = crate::main_hook::needs_refresh(ctx)?;
        let record = if refresh {
            StepRecord::simple(
                "init",
                "init",
                "main hook",
                StepStatus::Planned,
                "aigit init",
            )
            .with_affects(vec![".git/hooks/post-commit".into()])
            .with_note(Some("将更新主检出钩子".into()))
        } else {
            StepRecord::simple("init", "init", "center", StepStatus::Skip, "aigit init")
                .with_note(Some("中心已存在，跳过".into()))
        };
        return Ok(PlannedStep {
            record,
            action: refresh.then_some(Action::Init {
                main_branch: None,
                precheck: None,
            }),
            disclose_global: false,
        });
    }
    let precheck = repo::inspect_init_precheck(ctx, main_branch);
    let command = match main_branch {
        Some(b) => format!("aigit init --main {b}"),
        None => "aigit init".into(),
    };
    let blocked = crate::program::find_runnable_aigit().is_none();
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
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::Init {
            main_branch: main_branch.map(str::to_string),
            precheck: Some(precheck),
        }),
        disclose_global: false,
    })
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

pub(crate) fn make_plugin_install_step(insp: &PluginInspection, repair: bool) -> PlannedStep {
    let name = insp.plugin.as_str();
    let mut command = plugins::install_command_label(insp.plugin);
    if insp.registered && insp.on_path && !insp.needs_reinstall && !insp.blocked_custom {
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
    if let Some(why) = &insp.unsupported {
        let record = StepRecord::simple(
            format!("plugin:{name}"),
            "plugin_install",
            name,
            StepStatus::Skip,
            command,
        )
        .with_note(Some(format!("跳过：{why}")));
        return PlannedStep {
            record,
            action: None,
            disclose_global: false,
        };
    }
    let needs_repair = insp
        .status
        .as_ref()
        .and_then(plugins::repair_notice)
        .is_some();
    let mut affects = vec![".git/config".into()];
    if needs_repair {
        command.push_str(" --repair");
        affects.push(format!("<数据目录>/{name}"));
    }
    let err_code = if insp.blocked_custom {
        Some("config".into())
    } else if !insp.on_path {
        Some("plugin_not_found".into())
    } else if needs_repair && !repair {
        Some("format".into())
    } else {
        None
    };
    let blocked = err_code.is_some();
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
    .with_affects(affects)
    .with_note((!blocked).then(|| insp.refresh_note.clone()).flatten())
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
