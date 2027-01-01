use super::{config::Config, place::Place};
use crate::contract::HookEvent;
use aigit_plugin_kit::{
    aigit::PluginLocator,
    git::Git,
    platform::{TimedOutput, run_with_timeout},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Command, time::Duration};

#[derive(Deserialize)]
struct Answer {
    protocol: u32,
    ok: bool,
    #[serde(default)]
    text: Value,
    #[serde(default)]
    commits: BTreeMap<String, Explained>,
}

/// What a commit belongs to, in the words of the plugin that knows.
/// `name` identifies the work across commits; `points` are said once each.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Explained {
    pub(super) name: String,
    pub(super) text: String,
    #[serde(default)]
    pub(super) points: Vec<String>,
}

pub(super) fn ask(place: &Place, event: &HookEvent, at: u64) -> Vec<String> {
    let plugins = &Config::load_for(place).turn_start;
    if plugins.is_empty() {
        return Vec::new();
    }
    let input = json!({
        "protocol": 1,
        "agent": event.host,
        "session": event.session,
        "dir": place.root,
        "start": at
    })
    .to_string();
    ask_plugins(
        place,
        plugins,
        "turnStart",
        "agent-turn-start",
        &input,
        text,
    )
}

pub(super) fn at_end(place: &Place, event: &HookEvent, at: u64) -> Vec<String> {
    let plugins = &Config::load_for(place).turn_end;
    if plugins.is_empty() {
        return Vec::new();
    }
    let input = json!({
        "protocol": 1,
        "agent": event.host,
        "session": event.session,
        "dir": place.root,
        "at": at
    })
    .to_string();
    ask_plugins(place, plugins, "turnEnd", "agent-turn-end", &input, text)
}

pub(super) fn on_write(
    place: &Place,
    event: &HookEvent,
    at: u64,
    phase: &str,
    paths: &[String],
) -> Vec<String> {
    let plugins = &Config::load_for(place).on_write;
    if plugins.is_empty() {
        return Vec::new();
    }
    let input = json!({
        "protocol": 1,
        "phase": phase,
        "agent": event.host,
        "session": event.session,
        "dir": place.root,
        "at": at,
        "paths": paths
    })
    .to_string();
    ask_plugins(place, plugins, "onWrite", "agent-on-write", &input, text)
}

/// Ask what landed commits were for. Commits nobody knows are left out.
pub(super) fn explain(place: &Place, commits: &[&str]) -> BTreeMap<String, Explained> {
    if commits.is_empty() {
        return BTreeMap::new();
    }
    let plugins = &Config::load_for(place).origin;
    if plugins.is_empty() {
        return BTreeMap::new();
    }
    let input = json!({"protocol": 1, "dir": place.root, "commits": commits}).to_string();
    let answers = ask_plugins(place, plugins, "origin", "agent-origin", &input, |answer| {
        Ok(Some(answer.commits))
    });
    let mut all = BTreeMap::new();
    for (commit, explained) in answers.into_iter().flatten() {
        if !explained.name.trim().is_empty() {
            all.entry(commit).or_insert(explained);
        }
    }
    all
}

fn ask_plugins<T: Send>(
    place: &Place,
    plugins: &BTreeMap<String, String>,
    kind: &str,
    subcommand: &str,
    input: &str,
    parse: impl Fn(Answer) -> Result<Option<T>, String> + Sync,
) -> Vec<T> {
    let locator = PluginLocator::load(&Git {
        common_dir: place.common.clone(),
        data_dir: place.data(),
        config_error: Some("config"),
    });
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for (name, version) in plugins {
            if version != "v1"
                || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                aigit_plugin_kit::warn!("aigit-agent: {kind}.{name} 配置无效");
                continue;
            }
            let Some(path) = locator.find(name) else {
                aigit_plugin_kit::warn!("aigit-agent: 找不到 aigit-{name}");
                continue;
            };
            let (dir, parse) = (&place.root, &parse);
            workers.push(scope.spawn(move || {
                match invoke(&path, dir, subcommand, input).and_then(parse) {
                    Ok(answer) => answer,
                    Err(error) => {
                        aigit_plugin_kit::warn!("aigit-agent: {kind}.{name} {error}");
                        None
                    }
                }
            }));
        }
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok().flatten())
            .collect()
    })
}

fn invoke(path: &Path, dir: &Path, subcommand: &str, input: &str) -> Result<Answer, String> {
    let mut cmd = Command::new(path);
    cmd.current_dir(dir).args([subcommand, "--json"]);
    let output = run_with_timeout(
        &mut cmd,
        Some(input.as_bytes()),
        (subcommand != "agent-turn-end").then_some(Duration::from_secs(1)),
    )
    .map_err(|e| e.to_string())?;
    let TimedOutput::Completed(output) = output else {
        return Err("超时".into());
    };
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        return Err(format!("退出状态 {}", output.status));
    }
    let answer: Answer = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    if !answer.ok || answer.protocol != 1 {
        return Err("回答失败或协议不符".into());
    }
    Ok(answer)
}

fn text(answer: Answer) -> Result<Option<String>, String> {
    if answer.text.is_null() {
        return Ok(None);
    }
    let text = answer.text.as_str().ok_or("text 必须是字符串或 null")?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut text = text.to_owned();
    if let Some((end, _)) = text.char_indices().nth(995)
        && text.chars().count() > 1000
    {
        text.truncate(end);
        text.push_str("…（截断）");
    }
    Ok(Some(text))
}
