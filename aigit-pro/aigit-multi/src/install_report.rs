//! `aigit multi install` 的 `--dry-run` 报告与人类可读总结。

use crate::config::GITHUB_PUSH_INTERVAL;
use crate::install::InstallOpts;
use crate::remote::RemoteRefs;
use crate::trunk::Relation;
use crate::{MainInfo, Repo, Result, err, short_id};
use serde_json::{Value, json};

#[allow(clippy::too_many_arguments)]
pub(crate) fn dry_run_report(
    repo: &Repo,
    opts: &InstallOpts,
    main_info: &MainInfo,
    remote_url: &str,
    remote_refs: &RemoteRefs,
    notices: &[String],
    already_installed: bool,
    effective_versions: bool,
    will_set_github_interval: bool,
) -> Result<(Value, String)> {
    let mut actions = Vec::new();
    match &remote_refs.main {
        None => actions.push(format!(
            "推送本机主干 {} 到远端 refs/heads/{}",
            short_id(&main_info.main),
            main_info.branch
        )),
        Some(rm) => {
            if repo.has_commit(rm)? && !repo.merge_base_exists(&main_info.main, rm)? {
                return err(
                    "unrelated",
                    format!(
                        "步骤 3（核对历史）预检失败：本机主干（{}）与远端 {}（{}）没有共同的提交",
                        short_id(&main_info.main),
                        main_info.branch,
                        short_id(rm)
                    ),
                );
            }
            actions.push(format!(
                "拉取远端 refs/heads/{}（{}）并核对共同历史",
                main_info.branch,
                short_id(rm)
            ));
        }
    }
    let mut config_writes = vec![format!("aigit-multi.remote = {}", opts.remote)];
    if opts.main_only {
        config_writes.push("aigit-multi.versions = false".to_string());
    }
    if will_set_github_interval {
        config_writes.push(format!(
            "aigit-multi.pushInterval = {GITHUB_PUSH_INTERVAL}（远端为 github.com）"
        ));
    }
    actions.push(format!("写入 git 配置：{}", config_writes.join("；")));
    let round_desc = if effective_versions {
        "登记到 aigit.onEvent 和 aigit.status，并执行第一轮同步（含现状单与版本）"
    } else {
        "登记到 aigit.onEvent 和 aigit.status，并执行第一轮同步（仅共用主干）"
    };
    actions.push(round_desc.to_string());

    let out = json!({
        "ok": true,
        "installed": already_installed,
        "changed": false,
        "dry_run": true,
        "remote": opts.remote,
        "url": remote_url,
        "versions": effective_versions,
        "github_push_interval": will_set_github_interval.then_some(GITHUB_PUSH_INTERVAL),
        "notices": notices,
        "actions": actions,
        "trunk_relation": Value::Null,
        "remote_machines": remote_refs.machines.len(),
        "received": 0,
        "pushed_main": false,
        "pushed_versions": 0,
    });
    let mut lines = vec![format!(
        "[dry-run] 计划接上远端 {}（{}）：",
        opts.remote, remote_url
    )];
    for n in notices {
        lines.push(format!("  {n}"));
    }
    if !opts.main_only && !effective_versions {
        lines
            .push("  提示：上级 git 配置已将 aigit-multi.versions 设为 false，将仅共用主干".into());
    }
    for (idx, a) in actions.iter().enumerate() {
        lines.push(format!("  {}. {a}", idx + 1));
    }
    Ok((out, lines.join("\n")))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_install_text(
    opts: &InstallOpts,
    remote_url: &str,
    effective_versions: bool,
    global_versions_off: bool,
    notices: &[String],
    set_github_interval: bool,
    rel: Relation,
    remote_machines: usize,
    received: usize,
    pushed_main: bool,
    pushed_versions: usize,
) -> String {
    let mut lines = notices.to_vec();
    let mode = if !effective_versions {
        "（仅共用主干）"
    } else {
        ""
    };
    lines.push(format!(
        "aigit-multi：已接上远端 {}（{}）{mode}",
        opts.remote, remote_url
    ));
    if global_versions_off {
        lines.push(
            "提示：全局或系统 git 配置已设 aigit-multi.versions=false，当前仅共用主干；要共享版本请先改掉该配置"
                .into(),
        );
    }
    if set_github_interval {
        lines.push(format!(
            "远端是 github.com，已将 aigit-multi.pushInterval 设为 {GITHUB_PUSH_INTERVAL} 秒（GitHub 建议每分钟最多 6 次推送）"
        ));
    }
    match rel {
        Relation::Behind => lines
            .push("主干状态：本机在后，尚未合上共有主干（可运行 aigit multi status 查看）".into()),
        Relation::Diverged => lines
            .push("主干状态：与共有主干分叉，尚未合上（可运行 aigit multi status 查看）".into()),
        _ => {}
    }
    if !effective_versions {
        lines.push(format!(
            "第一轮完成：推主干={}",
            if pushed_main { "是" } else { "否" }
        ));
    } else {
        lines.push(format!(
            "第一轮完成：远端 {remote_machines} 台机器，拿到 {received} 个改动，推主干={}，推版本={pushed_versions}",
            if pushed_main { "是" } else { "否" }
        ));
    }
    lines.join("\n")
}
