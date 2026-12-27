use super::{config::Config, place::Place};
use crate::contract::HookEvent;
use aigit_plugin_kit::{
    aigit::PluginLocator,
    git::Git,
    platform::{TimedOutput, run_with_timeout},
};
use serde::Deserialize;
use serde_json::json;
use std::{path::Path, process::Command, time::Duration};

#[derive(Deserialize)]
struct Answer {
    protocol: u32,
    ok: bool,
    text: serde_json::Value,
}

pub(super) fn ask(place: &Place, event: &HookEvent, at: u64) -> Vec<String> {
    let plugins = &Config::load_for(place).turn_start;
    if plugins.is_empty() {
        return Vec::new();
    }
    let locator = PluginLocator::load(&Git {
        common_dir: place.common.clone(),
        data_dir: place.data(),
        config_error: Some("config"),
    });
    let input=json!({"protocol":1,"agent":event.host,"session":event.session,"dir":place.root,"start":at}).to_string();
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for (name, version) in plugins {
            if version != "v1"
                || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                eprintln!("aigit-agent: turnStart.{name} 配置无效");
                continue;
            }
            let Some(path) = locator.find(name) else {
                eprintln!("aigit-agent: 找不到 aigit-{name}");
                continue;
            };
            let input = &input;
            let dir = &place.root;
            workers.push(scope.spawn(move || match invoke(&path, dir, input) {
                Ok(text) => text,
                Err(error) => {
                    eprintln!("aigit-agent: turnStart.{name} {error}");
                    None
                }
            }));
        }
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok().flatten())
            .collect()
    })
}

fn invoke(path: &Path, dir: &Path, input: &str) -> Result<Option<String>, String> {
    let mut cmd = Command::new(path);
    cmd.current_dir(dir).args(["agent-turn-start", "--json"]);
    let output = run_with_timeout(
        &mut cmd,
        Some(input.as_bytes()),
        Some(Duration::from_secs(1)),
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
