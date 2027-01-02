//! 登记的插件交一份不可变的 blob，跟本机现状单同一次推送、同一个序号。
//! 只调本机主动登记的程序。收到的单子既不能指定程序，也不能指定操作。
use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::peer_sync::PeerSyncOutcome;
use crate::round_outcome::RoundCtx;
use crate::state::PeerError;
use crate::{Error, Repo, Result, err, short_id};
use aigit_plugin_kit::{
    aigit,
    platform::{self, TimedOutput},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Publish,
    Receive,
    Both,
}

pub(crate) fn refresh(
    repo: &Repo,
    programs: &crate::Programs,
    cfg: &Config,
    machine: &str,
    now: i64,
    last: &mut BTreeMap<String, i64>,
) -> Vec<String> {
    last.retain(|name, _| cfg.fact_refresh.contains_key(name));
    let mut failures = Vec::new();
    if !cfg.versions {
        return failures;
    }
    for (name, seconds) in &cfg.fact_refresh {
        if !matches!(
            cfg.facts.get(name),
            Some(Capability::Publish | Capability::Both)
        ) {
            continue;
        }
        if last.get(name).is_some_and(|previous| {
            let elapsed = now.saturating_sub(*previous);
            elapsed >= 0 && (elapsed as u64) < *seconds
        }) {
            continue;
        }
        let mut args = json!({"protocol":1,"op":"refresh","machine":machine});
        let provider = fact_provider(cfg, name, &mut args);
        if let Err(error) = invoke_provider(
            repo,
            programs,
            provider,
            &args,
            cfg.remote_timeout_duration(),
        ) {
            failures.push(error.message);
        }
        last.insert(name.clone(), now);
    }
    failures
}

fn fact_provider<'a>(cfg: &'a Config, name: &'a str, args: &mut Value) -> &'a str {
    if let Some(provider) = cfg.fact_providers.get(name) {
        args["name"] = json!(name);
        provider
    } else {
        name
    }
}

pub(crate) fn provider(key: &str, value: Option<&str>) -> Result<Option<String>> {
    match value {
        Some("off") => Ok(None),
        Some(value) if let Some(name) = value.strip_prefix("v1:") => {
            crate::config::validate_plugin_name(name)?;
            Ok(Some(name.into()))
        }
        _ => err("protocol", format!("{key} 需要 v1:<插件名> 或 off")),
    }
}

impl Capability {
    pub(crate) fn parse(name: &str, value: Option<&str>) -> Result<Self> {
        crate::config::validate_plugin_name(name)?;
        match value {
            Some("v1:publish") => Ok(Self::Publish),
            Some("v1:receive") => Ok(Self::Receive),
            Some("v1:both") => Ok(Self::Both),
            _ => err(
                "protocol",
                format!("aigit-multi.fact.{name} 需要 v1:publish、v1:receive 或 v1:both"),
            ),
        }
    }
}

pub(crate) fn receiver_config(
    repo: &Repo,
    cfg: &Config,
) -> Vec<Option<aigit_plugin_kit::platform::FileStamp>> {
    if !cfg.versions || cfg.facts.values().all(|cap| *cap == Capability::Publish) {
        return Vec::new();
    }
    aigit_plugin_kit::git::ConfigWatch::<()>::new(&repo.common_dir)
        .paths()
        .iter()
        .map(|p| aigit_plugin_kit::platform::file_stamp(p))
        .collect()
}

pub(crate) fn outgoing(
    repo: &Repo,
    cfg: &Config,
) -> Result<(BTreeMap<String, String>, BTreeSet<String>)> {
    const FACTS: &str = "refs/aigit/facts/";
    let mut prefixes = Vec::new();
    if cfg.versions && cfg.facts.values().any(|cap| *cap != Capability::Receive) {
        prefixes.push(FACTS);
    }
    if cfg.versions && cfg.drafts.is_some() {
        prefixes.push(crate::refs::DRAFT_PINS_PREFIX);
    }
    let mut facts = BTreeMap::new();
    let mut pins = BTreeSet::new();
    for (reference, oid) in repo.list_refs_many(&prefixes)? {
        if let Some(name) = reference.strip_prefix(FACTS) {
            if matches!(
                cfg.facts.get(name),
                Some(Capability::Publish | Capability::Both)
            ) {
                facts.insert(name.to_string(), oid);
            }
        } else if reference.starts_with(crate::refs::DRAFT_PINS_PREFIX) {
            pins.insert(oid);
        }
    }
    Ok((facts, pins))
}

#[derive(Deserialize)]
struct SourceError {
    machine: String,
    #[serde(default)]
    error: Option<String>,
    text: String,
}

/// 警报里指认一台机器：名字加短号，没收到过它的名字就只写短号。
fn machine_label(peers: &PeerSyncOutcome, machine: &str) -> String {
    let parsed = peers
        .accepted
        .get(machine)
        .and_then(|oid| peers.parsed_cache.get(oid));
    let name = match parsed {
        Some(ParsedManifest::Active(m)) => Some(m.name.as_str()),
        Some(ParsedManifest::Forgotten(f)) => f.name.as_deref(),
        _ => None,
    };
    match name.filter(|name| !name.is_empty()) {
        Some(name) => format!("{name}（{}）", short_id(machine)),
        None => short_id(machine).to_string(),
    }
}

/// 只从收下的现状单取事实。缺失、注销、乱序的单子照常走 peer_sync 的规则。
pub(crate) fn receive(
    ctx: &RoundCtx<'_>,
    main: &str,
    peers: &mut PeerSyncOutcome,
) -> Result<Vec<PeerError>> {
    if !ctx.cfg.versions
        || !ctx
            .cfg
            .facts
            .values()
            .any(|cap| *cap != Capability::Publish)
    {
        return Ok(Vec::new());
    }
    let missing: Vec<_> = peers
        .accepted
        .values()
        .filter(|oid| !peers.parsed_cache.contains_key(*oid))
        .cloned()
        .collect();
    for (oid, record) in manifest::read_commits_map(ctx.repo, &missing)? {
        if let Ok(parsed) = record {
            peers.parsed_cache.insert(oid, parsed);
        }
    }

    let mut deliveries = BTreeMap::new();
    for (name, cap) in &ctx.cfg.facts {
        if *cap == Capability::Publish {
            continue;
        }
        let mut sources = BTreeMap::new();
        for (machine, oid) in &peers.accepted {
            if machine == &ctx.main_info.machine {
                continue;
            }
            if let Some(ParsedManifest::Active(record)) = peers.parsed_cache.get(oid)
                && record.facts.contains_key(name)
            {
                sources.insert(machine, record.as_ref());
            }
        }
        deliveries.insert(name, sources);
    }
    let entries = deliveries
        .iter()
        .flat_map(|(name, sources)| sources.values().map(|&record| (record, name.as_str())));
    let mut reader = manifest::FactReader::for_restore(ctx.repo, entries.clone());
    for (record, name) in entries {
        reader.restore(record, name)?;
    }
    drop(reader);

    let mut failures = Vec::new();
    let mut rejected = Vec::new();
    for (name, records) in deliveries {
        let sources: BTreeMap<_, _> = records
            .into_iter()
            .map(|(machine, record)| (machine, &record.facts[name]))
            .collect();
        let mut args = json!({"protocol":1,"op":"receive","machine":ctx.main_info.machine,"main":main,"sources":sources});
        let provider = fact_provider(ctx.cfg, name, &mut args);
        match invoke(ctx, provider, &args) {
            Ok(result) => {
                if let Some(errors) = result.get("peer_errors") {
                    let errors: Vec<SourceError> =
                        serde_json::from_value(errors.clone()).map_err(|e| {
                            Error::new(
                                "protocol",
                                format!("aigit {provider} 的 peer_errors 无效：{e}"),
                            )
                        })?;
                    for error in errors {
                        let next = if error.error.as_deref() == Some("format") {
                            "；请在那台机器上升级 aigit 后同步一次"
                        } else {
                            ""
                        };
                        rejected.push(PeerError {
                            text: format!(
                                "机器 {} 的 {name} 未接收：{}{next}",
                                machine_label(peers, &error.machine),
                                error.text
                            ),
                            machine: error.machine,
                            since: ctx.started_at,
                            code: error.error,
                        });
                    }
                }
            }
            Err(e) => failures.push(e.message),
        }
    }
    if !failures.is_empty() {
        return err("fact_plugin", failures.join("\n"));
    }
    Ok(rejected)
}

pub(crate) fn invoke(ctx: &RoundCtx<'_>, name: &str, args: &Value) -> Result<Value> {
    invoke_provider(ctx.repo, &ctx.programs, name, args, ctx.timeout())
}

fn invoke_provider(
    repo: &Repo,
    programs: &crate::Programs,
    name: &str,
    args: &Value,
    timeout: Option<std::time::Duration>,
) -> Result<Value> {
    let input = serde_json::to_vec(args)?;
    let program = programs.find(repo, name)?;
    let mut command = aigit::command_with(&repo.common_dir, Some(program.as_os_str()));
    command
        .env("AIGIT_EXE", aigit::exe())
        .args(["multi-facts", "--json"]);
    let output = platform::run_with_timeout(&mut command, Some(&input), timeout).map_err(|e| {
        Error::new(
            "fact_plugin",
            format!("无法调用 aigit {name} multi-facts：{e}"),
        )
    })?;
    let TimedOutput::Completed(out) = output else {
        return err("fact_plugin", format!("aigit {name} multi-facts 超时"));
    };
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if !out.status.success() || reply["ok"] != true {
        let detail = reply["message"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).to_string());
        let code = if reply["error"] == "aigit" {
            "aigit"
        } else {
            "fact_plugin"
        };
        return err(code, format!("aigit {name} multi-facts 失败：{detail}"));
    }
    if reply["protocol"] != 1 || reply["op"] != args["op"] {
        return err(
            "protocol",
            format!(
                "aigit {name} 需要支持 multi-facts v1 的 {} 操作",
                args["op"]
            ),
        );
    }
    Ok(reply["result"].clone())
}
