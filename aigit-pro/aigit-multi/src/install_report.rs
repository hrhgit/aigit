//! `aigit multi install` 的 `--dry-run` 报告与人类可读总结。

use crate::branch_check;
use crate::config::GITHUB_PUSH_INTERVAL;
use crate::install::{self, InstallOpts};
use crate::remote::RemoteRefs;
use crate::status_render::format_machine_counts;
use crate::trunk::Relation;
use crate::{Error, MainInfo, Repo, Result, err, short_id};
use serde_json::{Value, json};

pub(crate) struct DryRunInput<'a> {
    pub opts: &'a InstallOpts,
    pub main_info: &'a MainInfo,
    pub remote_url: &'a str,
    pub remote_refs: &'a RemoteRefs,
    pub notices: &'a [String],
    pub already_installed: bool,
    pub effective_versions: bool,
    pub will_set_github_interval: bool,
}

pub(crate) struct InstallSummary<'a> {
    pub opts: &'a InstallOpts,
    pub remote_url: &'a str,
    pub effective_versions: bool,
    pub global_versions_off: bool,
    pub poll_interval: u64,
    pub running: bool,
    pub notices: &'a [String],
    pub set_github_interval: bool,
    pub rel: Relation,
    pub active_machines: usize,
    pub forgotten_machines: usize,
    pub received: usize,
    pub pushed_main: bool,
    pub pushed_versions: usize,
}

pub(crate) fn dry_run_report(repo: &Repo, input: &DryRunInput<'_>) -> Result<(Value, String)> {
    // 顺序与实际执行（步骤 3 核对分支与历史 -> 步骤 4 写配置与登记 -> 步骤 5 第一轮同步并拉起常驻）严格一致。
    let local_peers =
        install::read_local_peer_manifests(repo, &input.main_info.machine, input.remote_refs)?;
    branch_check::check_install_branch(
        &input.main_info.branch,
        &input.main_info.machine,
        &input.opts.remote,
        &local_peers,
        &input.remote_refs.heads,
    )
    .map_err(|e| Error::new(e.code, format!("步骤 3（核对历史）预检失败：{}", e.message)))?;

    let actions = build_dry_run_actions(repo, input)?;
    let running = repo.is_daemon_running()?;
    let out = json!({
        "ok": true,
        "installed": input.already_installed,
        "changed": false,
        "dry_run": true,
        "running": running,
        "remote": input.opts.remote,
        "url": input.remote_url,
        "site": repo.site(),
        "versions": input.effective_versions,
        "github_push_interval": input.will_set_github_interval.then_some(GITHUB_PUSH_INTERVAL),
        "notices": input.notices,
        "actions": actions,
        "trunk_relation": Value::Null,
        "remote_machines": input.remote_refs.machines.len(),
        "active_machines": 0,
        "forgotten_machines": 0,
        "received": 0,
        "pushed_main": false,
        "pushed_versions": 0,
    });
    let text = render_dry_run_text(input, &actions);
    Ok((out, text))
}

fn build_dry_run_actions(repo: &Repo, input: &DryRunInput<'_>) -> Result<Vec<String>> {
    let mut actions = Vec::new();
    if let Some(rm) = &input.remote_refs.main {
        if repo.has_commit(rm)? && !repo.merge_base_exists(&input.main_info.main, rm)? {
            return err(
                "unrelated",
                format!(
                    "步骤 3（核对历史）预检失败：本机主干（{}）与远端 {}（{}）没有共同的提交",
                    short_id(&input.main_info.main),
                    input.main_info.branch,
                    short_id(rm)
                ),
            );
        }
        actions.push(format!(
            "拉取远端 refs/heads/{}（{}）并核对共同历史",
            input.main_info.branch,
            short_id(rm)
        ));
    }

    let mut config_writes = vec![format!("aigit-multi.remote = {}", input.opts.remote)];
    if input.opts.main_only {
        config_writes.push("aigit-multi.versions = false".to_string());
    }
    if input.will_set_github_interval {
        config_writes.push(format!(
            "aigit-multi.pushInterval = {GITHUB_PUSH_INTERVAL}（远端为 github.com）"
        ));
    }
    actions.push(format!("写入 git 配置：{}", config_writes.join("；")));
    actions.push("登记到 aigit.onEvent 和 aigit.status".to_string());

    let mode_desc = if input.effective_versions {
        "含现状单与版本"
    } else {
        "仅共用主干"
    };
    let step5_desc = match &input.remote_refs.main {
        None => format!(
            "执行第一轮同步（推送本机主干 {} 到远端 refs/heads/{}，{mode_desc}），并在后台启动同步程序",
            short_id(&input.main_info.main),
            input.main_info.branch
        ),
        Some(_) => format!("执行第一轮同步（{mode_desc}），并在后台启动同步程序"),
    };
    actions.push(step5_desc);
    Ok(actions)
}

fn render_dry_run_text(input: &DryRunInput<'_>, actions: &[String]) -> String {
    let mut lines = vec![format!(
        "[dry-run] 计划接上远端 {}（{}）：",
        input.opts.remote, input.remote_url
    )];
    for n in input.notices {
        lines.push(format!("  {n}"));
    }
    if !input.opts.main_only && !input.effective_versions {
        lines
            .push("  提示：上级 git 配置已将 aigit-multi.versions 设为 false，将仅共用主干".into());
    }
    for (idx, a) in actions.iter().enumerate() {
        lines.push(format!("  {}. {a}", idx + 1));
    }
    lines.join("\n")
}

pub(crate) fn render_install_text(s: &InstallSummary<'_>) -> String {
    let mut lines = s.notices.to_vec();
    let mode = if !s.effective_versions {
        "（仅共用主干）"
    } else {
        ""
    };
    lines.push(format!(
        "aigit-multi：已接上远端 {}（{}）{mode}",
        s.opts.remote, s.remote_url
    ));
    if s.global_versions_off {
        lines.push(
            "提示：全局或系统 git 配置已设 aigit-multi.versions=false，当前仅共用主干；要共享版本请先改掉该配置"
                .into(),
        );
    }
    if s.set_github_interval {
        lines.push(format!(
            "远端是 github.com，已将 aigit-multi.pushInterval 设为 {GITHUB_PUSH_INTERVAL} 秒（GitHub 建议每分钟最多 6 次推送）"
        ));
    }
    match s.rel {
        Relation::Behind => lines
            .push("主干状态：本机在后，尚未合上共有主干（可运行 aigit multi status 查看）".into()),
        Relation::Diverged => lines
            .push("主干状态：与共有主干分叉，尚未合上（可运行 aigit multi status 查看）".into()),
        _ => {}
    }
    if !s.effective_versions {
        lines.push(format!(
            "第一轮完成：推主干={}",
            if s.pushed_main { "是" } else { "否" }
        ));
    } else {
        let counts = format_machine_counts(s.active_machines, s.forgotten_machines);
        lines.push(format!(
            "第一轮完成：{counts}，拿到 {} 个改动，推主干={}，推版本={}",
            s.received,
            if s.pushed_main { "是" } else { "否" },
            s.pushed_versions
        ));
    }
    if s.running {
        lines.push(format!(
            "后台同步程序已启动（每 {} 秒问一次远端；停用请运行 aigit multi stop）",
            s.poll_interval
        ));
    } else {
        lines.push(
            "提示：当前配置已设 aigit-multi.paused=true，未启动后台同步程序（运行 aigit multi start 启动）"
                .into(),
        );
    }
    lines.join("\n")
}
