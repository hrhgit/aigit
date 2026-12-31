//! Check the command that Codex will run, then ask Codex to verify its approvals.
use super::PLUGIN_ID;
use super::package::{CACHE, EVENTS, Package, SOURCE};
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use toml_edit::Item;

/// Return the first command needing user approval, or an error if the check failed.
pub(super) fn run(cli: &Path, package: &Package, config: &Item) -> Result<Option<String>, String> {
    // Both installed copies have already been checked byte for byte. All eight rules
    // invoke the same executable. Replay a single event without touching a real session.
    let hooks: Value = serde_json::from_str(&package.hooks).map_err(|e| e.to_string())?;
    let command = |event: &str| &hooks["hooks"][event][0]["hooks"][0]["command"];
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let home = tmp.path().canonicalize().map_err(|e| e.to_string())?;
    replay(command("SessionStart").as_str().unwrap(), &home)?;
    stage(&home, package, config).map_err(|e| format!("准备 Codex 检查目录失败：{e}"))?;
    let result = aigit_host_codex::listed_hooks(cli, &home)?;
    let entry = &result["data"][0];
    let missing = "Codex 未完整加载 aigit-agent@aigit 的八条命令，请核对 Codex 版本和插件登记";
    if !entry["errors"].as_array().is_some_and(Vec::is_empty) {
        return Err(missing.into());
    }
    let listed: Vec<_> = entry["hooks"]
        .as_array()
        .ok_or(missing)?
        .iter()
        .filter(|hook| hook["source"] == "plugin" && hook["pluginId"] == PLUGIN_ID)
        .collect();
    if listed.len() != EVENTS.len() {
        return Err(missing.into());
    }
    for event in EVENTS {
        let hook = listed
            .iter()
            .find(|hook| hook["command"] == *command(event))
            .ok_or(missing)?;
        if hook["enabled"] != true {
            return Err(format!(
                "Codex 的 {event} 已停用，请在 /hooks 启用并重开会话"
            ));
        }
        let reason = match hook["trustStatus"].as_str() {
            Some("trusted") => continue,
            Some("modified") => "插件内容已变更（modified）",
            Some("untrusted") => "命令尚未信任（untrusted）",
            _ => {
                return Err(format!(
                    "Codex 未报告 {event} 的信任状态，请核对 Codex CLI 版本"
                ));
            }
        };
        return Ok(Some(format!("Codex {event} {reason}")));
    }
    Ok(None)
}

fn replay(command: &str, home: &Path) -> Result<(), String> {
    let marker = "aigit-setup-check";
    let payload =
        json!({"session_id":marker,"hook_event_name":"SessionStart","cwd":home,"source":"startup"});
    let mut child = platform::shell_command(command, &[])
        .current_dir(home)
        .env("CODEX_HOME", home)
        .env_remove("AIGIT_AGENT_LOG")
        .env(
            "AIGIT_AGENT_REPLY",
            json!({"kind":"context","text":marker}).to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法试跑 Codex 命令 {command}：{e}"))?;
    let sent = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    let expected =
        json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":marker}});
    if !output.status.success()
        || sent.is_err()
        || serde_json::from_slice::<Value>(&output.stdout).ok() != Some(expected)
    {
        return Err(format!(
            "Codex 试跑 {command} 未收到预期回复（{}），请核对程序路径和执行权限，再运行 aigit setup --host codex",
            output.status
        ));
    }
    Ok(())
}

// Mirror only this verified package and its hook state. Never copy credentials,
// start a thread, or modify the user's configuration or trust decisions.
fn stage(home: &Path, package: &Package, config: &Item) -> std::io::Result<()> {
    let source = home.join(SOURCE);
    for dir in [&source, &home.join(CACHE).join(&package.version)] {
        for (name, bytes) in package.files() {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, bytes)?;
        }
    }
    let mut text = format!(
        "[features]\nhooks=true\n[marketplaces.aigit]\nsource_type=\"local\"\nsource={}\n[plugins.\"{PLUGIN_ID}\"]\nenabled=true\n",
        json!(source)
    );
    if let Some(states) = config
        .get("hooks")
        .and_then(|h| h.get("state"))
        .and_then(Item::as_table_like)
    {
        for (key, state) in states
            .iter()
            .filter(|(key, _)| key.starts_with("aigit-agent@aigit:"))
        {
            text.push_str(&format!("[hooks.state.{}]\n", json!(key)));
            for name in ["trusted_hash", "trusted_content_hash"] {
                if let Some(hash) = state.get(name).and_then(Item::as_str) {
                    text.push_str(&format!("{name}={}\n", json!(hash)));
                }
            }
            if let Some(enabled) = state.get("enabled").and_then(Item::as_bool) {
                text.push_str(&format!("enabled={enabled}\n"));
            }
        }
    }
    fs::write(home.join("config.toml"), text)
}
