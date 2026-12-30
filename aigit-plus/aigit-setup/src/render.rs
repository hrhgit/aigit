//! 给人看的中文终端输出：清晰列出每一步、跳过原因、失败位置与修复方式。

use crate::check::{CheckReport, VersionStatus};
use crate::config::{Plugin, Role};
use crate::notices;
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus};

fn format_filter_suffix(only: Option<&[Plugin]>, skip: Option<&[Plugin]>) -> String {
    if let Some(list) = only.filter(|l| !l.is_empty()) {
        let names: Vec<&str> = list.iter().map(|p| p.as_str()).collect();
        format!("，--only {}", names.join(","))
    } else if let Some(list) = skip.filter(|l| !l.is_empty()) {
        let names: Vec<&str> = list.iter().map(|p| p.as_str()).collect();
        format!("，--skip {}", names.join(","))
    } else {
        String::new()
    }
}

/// 渲染 `aigit setup` / `--dry-run` / `--remove` 的终端文本。
pub fn render_run(r: &RunReport) -> String {
    let mut lines = Vec::new();
    let scope = if r.global {
        "用户全局"
    } else {
        "本仓库"
    };
    let filter_suffix = format_filter_suffix(r.only.as_deref(), r.skip.as_deref());
    let remote_suffix = match &r.remote {
        Some(rem) => format!("，远端：{rem}"),
        None => String::new(),
    };
    let title = match r.mode {
        RunMode::Setup => format!(
            "aigit setup（角色：{}，宿主范围：{scope}{filter_suffix}{remote_suffix}）",
            r.role.as_str()
        ),
        RunMode::DryRun => format!(
            "aigit setup --dry-run（预览，不动手；角色：{}，宿主范围：{scope}{filter_suffix}{remote_suffix}）",
            r.role.as_str()
        ),
        RunMode::Remove => format!(
            "aigit setup --remove（角色：{}，宿主范围：{scope}{filter_suffix}）",
            r.role.as_str()
        ),
        RunMode::RemoveDryRun => format!(
            "aigit setup --remove --dry-run（预览，不动手；角色：{}，宿主范围：{scope}{filter_suffix}）",
            r.role.as_str()
        ),
    };
    lines.push(title);

    for step in &r.steps {
        lines.push(render_step(step));
        if should_render_affects(r, step) {
            lines.push(format!("    影响：{}", step.affects.join("、")));
        }
        if let Some(msg) = &step.message {
            lines.push(format!("    原因：{msg}"));
        }
        if let Some(hint) = &step.hint {
            lines.push(format!("    怎么修：{hint}"));
        }
    }

    if let Some(summary) = &r.host_summary {
        lines.push(notices::format_host_summary(summary));
    }

    for notice in &r.notices {
        lines.push(format!("提示：{notice}"));
    }

    lines.push(render_summary(r));
    lines.join("\n")
}

fn should_render_affects(r: &RunReport, step: &StepRecord) -> bool {
    if step.affects.is_empty() {
        return false;
    }
    match r.mode {
        RunMode::DryRun | RunMode::RemoveDryRun => step.status == StepStatus::Planned,
        RunMode::Setup | RunMode::Remove => {
            r.global
                && step.id == "extra-hosts"
                && (step.changed || step.has_host_without_dirs())
                && matches!(step.status, StepStatus::Done | StepStatus::Failed)
        }
    }
}

fn render_step(step: &StepRecord) -> String {
    let tag = match step.status {
        StepStatus::Done => "完成",
        StepStatus::Skip => "跳过",
        StepStatus::Planned => "计划",
        StepStatus::Blocked => "受阻",
        StepStatus::Failed => "失败",
        StepStatus::NotRun => "未执行",
    };
    let mut line = format!("  [{tag}] {} — {}", step.id, step.command);
    if let Some(note) = &step.note
        && !note.is_empty()
    {
        line.push_str(&format!("（{note}）"));
    }
    line
}

fn render_summary(r: &RunReport) -> String {
    if !r.ok {
        let step = r.failed_step.as_deref().unwrap_or("未知步骤");
        return match r.mode {
            RunMode::DryRun | RunMode::RemoveDryRun => {
                format!("预览发现前置条件未满足（卡在 {step}），请先按上面提示处理。")
            }
            RunMode::Setup | RunMode::Remove => {
                if !r.changed && r.steps.iter().all(|s| s.status != StepStatus::Done) {
                    format!(
                        "前置条件未满足（卡在 {step}），未对仓库做任何改动；请按上面提示处理后重跑同一条命令。"
                    )
                } else {
                    format!(
                        "已停在 {step}，后续步骤未执行，已完成步骤已保留；修好后重跑同一条命令即可继续。"
                    )
                }
            }
        };
    }
    match r.mode {
        RunMode::Setup | RunMode::Remove
            if r.steps.iter().any(StepRecord::has_host_without_dirs) =>
        {
            "全局操作已完成。".into()
        }
        RunMode::DryRun => {
            let todo = r
                .steps
                .iter()
                .filter(|s| s.status == StepStatus::Planned)
                .count();
            if todo == 0 {
                "预览完成：所有步骤都已就绪，无需改动。".into()
            } else {
                format!("预览完成：共 {todo} 步待执行，去掉 --dry-run 即可应用。")
            }
        }
        RunMode::RemoveDryRun => {
            let todo = r
                .steps
                .iter()
                .filter(|s| s.status == StepStatus::Planned)
                .count();
            if todo == 0 {
                "预览完成：没有需要撤掉的配置。".into()
            } else {
                format!("预览完成：共 {todo} 步待执行，去掉 --dry-run 即可卸载。")
            }
        }
        RunMode::Remove => {
            if r.changed {
                "卸载完成。".into()
            } else {
                "已是干净状态，没有改动。".into()
            }
        }
        RunMode::Setup => {
            let mut msg = if r.changed {
                "配置完成。".to_string()
            } else {
                "一切已就绪，本次无改动。".to_string()
            };
            let next = match r.role {
                Role::Local if r.remote.is_some() => {
                    "下一步：用 aigit connect <目录> 新建工作目录，或用 aigit multi status 查看多机状态。"
                }
                Role::Local => "下一步：用 aigit connect <目录> 新建工作目录，或直接开始干活。",
                Role::Client | Role::Server => "",
            };
            msg.push_str(next);
            msg
        }
    }
}

/// 渲染 `aigit setup --check` 的终端文本。
pub fn render_check(r: &CheckReport) -> String {
    let mut lines = Vec::new();
    let scope = if r.global {
        "用户全局"
    } else {
        "本仓库"
    };
    let cfg_role = r
        .configured_role
        .map(Role::as_str)
        .unwrap_or("未写入配置，按默认");
    let filter_suffix = format_filter_suffix(r.only.as_deref(), r.skip.as_deref());
    lines.push(format!(
        "aigit setup --check（角色：{}，配置：{cfg_role}，宿主范围：{scope}{filter_suffix}）",
        r.role.as_str()
    ));

    render_check_center_and_aigit(r, &mut lines);
    render_check_plugins_and_hosts(r, &mut lines);
    render_check_versions(r, &mut lines);

    if let Some(summary) = &r.host_summary {
        lines.push(notices::format_host_summary(summary));
    }
    for notice in &r.notices {
        lines.push(format!("提示：{notice}"));
    }

    if r.ok {
        lines.push("检查通过。".into());
    } else {
        lines.push(format!(
            "检查发现 {} 项问题，请按上面提示处理或重跑 aigit setup。",
            r.problems.len()
        ));
    }
    lines.join("\n")
}

fn render_check_center_and_aigit(r: &CheckReport, lines: &mut Vec<String>) {
    if r.center.ok {
        let main = r
            .center
            .main
            .as_deref()
            .map(aigit_plugin_kit::short_id)
            .unwrap_or("无");
        let kind = if r.center.bare {
            "裸仓库"
        } else {
            "工作仓库"
        };
        lines.push(format!("  [正常] 中心：已初始化（{kind}，主干 {main}）"));
    } else {
        let why = r.center.problem.as_deref().unwrap_or("未初始化");
        lines.push(format!("  [缺失] 中心：{why}"));
        if let Some(hint) = &r.center.hint {
            lines.push(format!("    怎么修：{hint}"));
        }
    }
    if r.versions.aigit.on_path {
        let ver = format_ver(&r.versions.aigit.version, r.versions.aigit.status);
        lines.push(format!("  [正常] aigit：在 PATH 上（{ver}）"));
    } else {
        lines.push("  [缺失] aigit：不在 PATH 上".into());
    }
    if let Some(mh) = &r.main_hook {
        let tag = match mh.state {
            "skipped" => "提示",
            "missing" => "缺失",
            "outdated" => "过期",
            _ => "异常",
        };
        lines.push(format!("  [{tag}] 主检出钩子（post-commit）：{}", mh.why));
    }
}

fn render_check_plugins_and_hosts(r: &CheckReport, lines: &mut Vec<String>) {
    for p in &r.plugins {
        let tag = if p.ok { "正常" } else { "缺失" };
        let ver = format_ver(&p.version, p.version_status);
        let reg = if p.registered {
            "已登记"
        } else {
            "未完整登记"
        };
        let on_path = if p.on_path {
            "在 PATH 上"
        } else {
            "不在 PATH 上"
        };
        lines.push(format!(
            "  [{tag}] 插件 {}：{reg}，{on_path}（{ver}）",
            p.name
        ));
        if let Some(prob) = &p.problem {
            lines.push(format!("    原因：{prob}"));
        }
        if let Some(why) = &p.unsupported {
            lines.push(format!("    没装：{why}"));
        }
        if let Some(hint) = &p.hint {
            lines.push(format!("    怎么修：{hint}"));
        }
    }
    if let Some(reg) = r.dir_hook_registered {
        let keys = crate::on_event::register_keys_text();
        if reg {
            lines.push(format!(
                "  [正常] 新工作目录自动接入：setup 已登记到 {keys}"
            ));
        } else {
            let reason = r
                .dir_hook_problem
                .as_deref()
                .unwrap_or("setup 未登记到 aigit.onEvent 和 aigit.status");
            lines.push(format!("  [缺失] 新工作目录自动接入：{reason}"));
            let hint = r
                .dir_hook_hint
                .as_deref()
                .unwrap_or("运行 aigit setup 自动登记");
            lines.push(format!("    怎么修：{hint}"));
        }
    }
    for h in &r.hosts {
        let tag = if !h.ok {
            "缺失"
        } else if h.installed {
            "正常"
        } else {
            "提示"
        };
        let state = match (h.scope.as_deref(), h.installed) {
            (Some("partial"), _) => "部分目录已接入".into(),
            (Some(s), true) => format!("已接入（{s}）"),
            _ => "未接入".into(),
        };
        let mut line = format!("  [{tag}] 宿主 {}：{state}", h.name);
        if h.active_scopes.len() > 1 {
            line.push_str(&format!(
                "（检测到的启用范围 {}）",
                h.active_scopes.join("、")
            ));
        }
        if h.dirs.len() > 1 {
            let ready = h.dirs.iter().filter(|d| d.installed).count();
            line.push_str(&format!("（{ready}/{} 个目录）", h.dirs.len()));
        }
        if let Some(note) = &h.note {
            line.push_str(&format!("（{note}）"));
        }
        lines.push(line);
        if let Some(prob) = &h.problem {
            lines.push(format!("    原因：{prob}"));
        }
        if let Some(hint) = &h.hint {
            lines.push(format!("    怎么修：{hint}"));
        }
    }
    render_check_generated_and_exclude(r, lines);
}

fn render_check_generated_and_exclude(r: &CheckReport, lines: &mut Vec<String>) {
    if let Some(gc) = &r.generated {
        if !gc.legacy_managed.is_empty() {
            let list = gc.legacy_managed.join("、");
            lines.push(format!(
                "  [提示] 生成物配置（aigit-setup.generated）：检测到旧版遗留记录 {list}（不影响 aigit.generated）"
            ));
            lines.push(
                "    怎么修：运行 aigit setup 或 git config --local --unset-all aigit-setup.generated 自动清理"
                    .into(),
            );
        } else if !gc.unowned.is_empty() {
            lines.push(format!(
                "  [提示] 生成物配置（aigit.generated）：保留已配置的宿主路径 {}（不由 setup 管理）",
                gc.unowned.join("、")
            ));
        } else {
            lines.push(
                "  [正常] 生成物配置（aigit.generated）：不由 setup 自动写入（改由各工作目录生成物清单识别）"
                    .into(),
            );
        }
    }
    if let Some(ex) = &r.exclude {
        let list = if ex.expected.is_empty() {
            "无".to_string()
        } else {
            ex.expected.join("、")
        };
        if ex.ok {
            lines.push(format!("  [正常] 忽略规则（info/exclude）：{list}"));
        } else {
            lines.push(format!("  [不一致] 忽略规则（info/exclude）：应为 {list}"));
            lines.push("    怎么修：运行 aigit setup 更新".into());
        }
    }
}

fn render_check_versions(r: &CheckReport, lines: &mut Vec<String>) {
    if !r.versions.consistent {
        let items: Vec<String> = r
            .versions
            .mismatches
            .iter()
            .map(|m| format!("{}={}（预期 {}）", m.program, m.version, m.expected))
            .collect();
        lines.push(format!("  [异常] 版本不一致：{}", items.join("、")));
    } else if !r.versions.unknown.is_empty() {
        lines.push(format!(
            "  [提示] 版本一致性：已知版本一致；尚不支持 --version --json（版本未知）：{}",
            r.versions.unknown.join("、")
        ));
    } else if let Some(exp) = &r.versions.expected {
        lines.push(format!("  [正常] 版本一致性：全部一致（{exp}）"));
    }
}

fn format_ver(version: &Option<String>, status: VersionStatus) -> String {
    match (status, version.as_deref()) {
        (VersionStatus::Ok, Some(v)) => format!("版本 {v}"),
        (VersionStatus::Unknown, _) => "版本未知".into(),
        (VersionStatus::Missing, _) => "程序缺失".into(),
        _ => "版本未知".into(),
    }
}
