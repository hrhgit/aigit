use crate::extension;
use aigit_plugin_kit::{
    aigit::identity::{environment_agent, host_agent},
    center,
    git::Git,
    platform,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    if args.iter().any(|arg| arg != "--json") {
        return json!({"ok":false,"error":"usage","message":"用法：aigit agent whoami [--json]"});
    }
    let (agent, source) = identity(cwd);
    let (host, session) = agent
        .as_deref()
        .and_then(|address| address.split_once('/'))
        .map_or((None, None), |(host, session)| (Some(host), Some(session)));
    let machine_id = center::request(cwd, &json!({"op":"main","on_disk":true}))
        .ok()
        .and_then(|reply| reply["machine"].as_str().map(str::to_owned));
    let machine = Git::discover(cwd, false)
        .ok()
        .and_then(|git| git.config("aigit.machineName").ok().flatten())
        .filter(|name| !name.trim().is_empty())
        .or_else(platform::hostname)
        .or_else(|| machine_id.as_ref().map(|id| id.chars().take(8).collect()));
    json!({
        "ok":true, "machine":machine, "machine_id":machine_id,
        "agent":agent, "host":host, "session":session, "source":source,
    })
}

fn identity(cwd: &Path) -> (Option<String>, &'static str) {
    if let Some(agent) = environment_agent() {
        return (Some(agent), "env");
    }

    let probes = extension::current_sessions(cwd);
    let working = || {
        super::place::Place::locate_at(cwd)
            .and_then(|place| super::turns::running_agents(&place).ok())
            .unwrap_or_default()
    };
    let mut direct = probes
        .iter()
        .filter_map(|(host, reply)| {
            host_agent(host, reply["current_session"].as_str()?).map(|agent| (host.as_str(), agent))
        })
        .collect::<Vec<_>>();
    // A host started from inside another one inherits the outer session ID.
    if direct.len() > 1 {
        let working = working();
        direct.retain(|(_, agent)| working.contains(agent));
    }
    let origins = probes
        .iter()
        .filter(|(_, reply)| reply["in_agent"] == true)
        .map(|(host, _)| host.as_str())
        .collect::<Vec<_>>();
    if let [(host, agent)] = direct.as_slice()
        && origins.iter().all(|origin| origin == host)
    {
        return (Some(agent.clone()), "host");
    }

    if direct.is_empty()
        && let [host] = origins.as_slice()
    {
        let mut here = working()
            .into_iter()
            .filter(|agent| agent.split_once('/').is_some_and(|(id, _)| id == *host));
        if let (Some(agent), None) = (here.next(), here.next()) {
            return (Some(agent), "directory");
        }
    }
    (None, "machine")
}

pub(super) fn text(value: &Value) -> String {
    let field = |key| value[key].as_str().unwrap_or("未知");
    let source = match field("source") {
        "env" => "AIGIT_AGENT",
        "host" => "宿主提供",
        "directory" => "当前目录的会话记录",
        _ => "机器",
    };
    format!(
        "机器 {}（{}）\n宿主 {}\n会话 {}\n来源 {}",
        field("machine"),
        field("machine_id"),
        field("host"),
        field("session"),
        source,
    )
}
