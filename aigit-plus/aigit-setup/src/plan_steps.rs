//! `aigit setup` 各步骤的纯规划构造器（init、config、插件、dir_connected 钩子、exclude 与多目录宿主 hook）。

use crate::Result;
use crate::config::{Plugin, ResolvedConfig, Role};
use crate::exclude;
use crate::hosts::{self, Host, HostInspection};
use crate::on_event;
use crate::plan::{Action, PlannedStep, SetupOpts};
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, RepoContext};
use crate::steps::{StepRecord, StepStatus};
use std::path::PathBuf;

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
                "aigit plugin remove setup --on-event --status",
            )
            .with_affects(vec![".git/config".into()])
            .with_note(Some("不再管理 agent，撤掉新建目录事件钩子".into()));
            steps.push(PlannedStep {
                record: rec,
                action: Some(Action::UnregisterDirHook),
                disclose_global: false,
            });
        }
        if exclude::inspect(git, ctx.project_dir())?.has_block {
            let path = exclude::exclude_path(git).display().to_string();
            let rec = StepRecord::simple(
                "uninstall:exclude",
                "exclude_remove",
                "info/exclude",
                StepStatus::Planned,
                "从 info/exclude 撤掉 .claude/、.agents/",
            )
            .with_affects(vec![path]);
            steps.push(PlannedStep {
                record: rec,
                action: Some(Action::RemoveExclude),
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
    let cmd = "aigit plugin add setup --on-event --status";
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

pub(crate) fn make_exclude_step(ctx: &RepoContext) -> Result<PlannedStep> {
    let cmd = "写入 info/exclude（.claude/、.agents/）";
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
            action: Some(Action::ApplyExclude),
            disclose_global: false,
        });
    };
    let insp = exclude::inspect(git, ctx.project_dir())?;
    if insp.up_to_date {
        let note = if insp.desired.is_empty() {
            "已在 exclude 或已被 git 跟踪，跳过"
        } else {
            "已写入，跳过"
        };
        let rec = StepRecord::simple("exclude", "exclude", "info/exclude", StepStatus::Skip, cmd)
            .with_affects(vec![insp.path.display().to_string()])
            .with_note(Some(note.into()));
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
    .with_affects(vec![insp.path.display().to_string()]);
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::ApplyExclude),
        disclose_global: false,
    })
}

pub(crate) fn append_remaining_placeholders(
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
        add_host_install_steps(ctx, cfg, opts.global, steps);
        for s in steps.iter_mut().filter(|s| s.record.kind == "host_install") {
            s.record.status = StepStatus::NotRun;
            s.action = None;
        }
    }
}

pub(crate) fn upstream_prereq_blocker(insp: &PluginInspection) -> Option<PlannedStep> {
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

pub(crate) fn make_init_step(center: &repo::CenterState, main_branch: Option<&str>) -> PlannedStep {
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

pub(crate) fn make_plugin_install_step(insp: &PluginInspection, role: Role) -> PlannedStep {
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
            .is_some_and(|p| p.contains("aigit-upstream.remote"));
    let err_code = if !insp.on_path {
        Some("plugin_not_found".into())
    } else if blocked {
        Some("config".into())
    } else {
        None
    };
    let note = insp
        .needs_upstream_reset
        .then(|| "切换角色前先撤掉旧的 upstream 登记".into());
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

pub(crate) fn add_host_install_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    steps: &mut Vec<PlannedStep>,
) {
    let workdirs = repo::list_workdirs(ctx);
    for host in Host::ALL {
        if global || !host.supports_project() || workdirs.len() <= 1 {
            let dir = workdirs.first().map(PathBuf::as_path).or(ctx.project_dir());
            if let Some(insp) = hosts::inspect_one(host, dir, &cfg.dsh_profiles) {
                let id = format!("host:{}", host.as_str());
                let target = host.as_str().to_string();
                steps.push(make_host_install_step(
                    ctx,
                    insp,
                    dir.map(PathBuf::from),
                    id,
                    target,
                    global,
                ));
            }
            continue;
        }
        for (idx, dir) in workdirs.iter().enumerate() {
            let Some(insp) = hosts::inspect_one(host, Some(dir.as_path()), &cfg.dsh_profiles)
            else {
                break;
            };
            let label = hosts::dir_label(dir, &workdirs);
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
                insp,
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
    } else if insp.global_outdated && global {
        Some("用户全局插件包仍为旧名称，自动迁移到新名称".into())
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
