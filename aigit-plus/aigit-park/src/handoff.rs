use crate::history::Park;
use crate::state::Journal;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Error, Result, aigit, center};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub fn open(git: &Git, park: &Park, journal: &Journal) -> Result<BTreeSet<String>> {
    update(git, park, journal, false)
}

pub fn update(
    git: &Git,
    park: &Park,
    journal: &Journal,
    verifying: bool,
) -> Result<BTreeSet<String>> {
    if journal.remote_origin {
        return Ok(BTreeSet::new());
    }
    let id = &park.id;
    let origin = &park.parked[0];
    let names = park
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let mut text = if let Some(upgrade) = &park.upgrade {
        let files = upgrade
            .targets
            .values()
            .flatten()
            .chain(&upgrade.unassigned)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "任务卡 {} 的接口升级已停放（{id}）。{}。请在来源机器适配 {files}。其他目录用 `aigit park join {id}` 接手，全部交齐并通过检查后一起放回。用 `aigit park status` 看进度。",
            upgrade.card,
            upgrade.alters.join("、")
        )
    } else {
        let failure = crate::checks::failure_label(&park.checks);
        format!(
            "{failure} {names}。来源提交 {origin} 已停放（{id}）。\n\
         目录里已有停下内容的作者可以直接修。其他接手人先运行 `aigit park join {id}`，把停下的内容合进自己的目录。\n\
         修好后提交或运行 `aigit publish` 记下版本。停放插件会重新检查，过了就自动放回。用 `aigit park status` 看判定。放回后再结束修复任务。"
        )
    };
    if let Some(attempt) = &journal.attempt {
        text.push_str(&format!(
            "\n最近一次放回遇到的问题：{}",
            attempt.problem.text
        ));
    }
    let mut joined = journal.joined.clone();
    if let Some(resolution) = &journal.resolution {
        joined.insert(resolution.dir.clone());
    }
    let response = call(
        git,
        "repair-open",
        json!({
            "version":1, "key":format!("park:{id}"), "origin":origin, "after":park.commit,
            "text":text, "paths":journal.paths, "verifying": verifying,
            "checked": journal.attempt.as_ref().map(|a| &a.versions),
            "joined":joined, "waiting":journal.waiting_paths,
        }),
    )?;
    Ok(serde_json::from_value(response["dirs"].clone())?)
}

pub fn close(git: &Git, id: &str, abandoned: bool) -> Result<()> {
    call(
        git,
        "repair-close",
        json!({"version":1,"key":format!("park:{id}"),"abandoned":abandoned}),
    )?;
    Ok(())
}

fn call(git: &Git, operation: &str, request: Value) -> Result<Value> {
    let command = ["test", operation, "--json"];
    let data = request.to_string();
    let out = aigit::run(&git.common_dir, &command, Some(data.as_bytes()))
        .ok_or_else(|| Error::new("aigit", format!("没能运行 aigit test {operation}")))?;
    let response = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    center::checked(response, &format!("aigit test {operation}"), &out.stderr)
}
