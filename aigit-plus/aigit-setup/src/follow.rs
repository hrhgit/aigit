//! 仓库的插件清单变了，本机照着做：和 `aigit setup` 同一套步骤，只走有变化的那几步。

use crate::config::{Plugin, ResolvedConfig};
use crate::parallel::map_parallel;
use crate::plan::{SetupOpts, add_agent_steps, execute_setup_plan};
use crate::plan_steps::{append_stale_steps, make_config_step, make_plugin_install_step};
use crate::plugins;
use crate::repo::RepoContext;
use crate::steps::{RunMode, RunReport, StepStatus};
use crate::{Error, Result};

/// 返回有没有动本机的登记。停在哪一步，下次还从那一步接着做。
pub(crate) fn run(mut ctx: RepoContext, cfg: &ResolvedConfig) -> Result<bool> {
    let opts = SetupOpts {
        start: ctx.start.clone(),
        ..SetupOpts::default()
    };
    let mut steps = Vec::new();
    append_stale_steps(&ctx, cfg, false, &mut steps)?;
    let inspected = map_parallel(&cfg.plugins, |&plugin| {
        plugins::inspect_plugin(&ctx, plugin)
    });
    for item in inspected {
        let found = item?;
        let step = make_plugin_install_step(&found, false);
        if step.record.status == StepStatus::Skip {
            continue;
        }
        steps.push(step);
        if found.plugin == Plugin::Agent {
            add_agent_steps(&ctx, &opts, &mut steps)?;
        }
    }
    // 装好了才记下来：没记下的，下次会再试。
    let config = make_config_step(cfg);
    if config.action.is_some() {
        steps.push(config);
    }
    if steps.is_empty() {
        return Ok(false);
    }
    let mut report = RunReport::new(RunMode::Setup, cfg.role, false, cfg.plugins.clone());
    execute_setup_plan(&mut ctx, cfg, &opts, steps, &mut report, &mut |_| {});
    if report.ok {
        return Ok(report.changed);
    }
    let step = report.failed_step.unwrap_or_default();
    let why = report.message.unwrap_or_default();
    Err(Error::new(
        "plugins",
        format!("没照仓库的清单装好插件，停在 {step}：{why}"),
    ))
}
