//! 本机采用共有主干前的插件交接。

use crate::alarms::Alarm;
use crate::round::RoundCtx;
use crate::state::State;
use crate::{Error, Result, err};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::platform::{TimedOutput, run_with_timeout};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ATTEMPTS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Optional,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeAdvance {
    remote: String,
    failures: BTreeMap<String, Failure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Failure {
    attempts: u8,
    detail: String,
    skipped_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_since: Option<i64>,
}

pub(crate) fn retain_registered(ctx: &RoundCtx<'_>, state: &mut State) {
    if let Some(progress) = &mut state.before_advance {
        progress
            .failures
            .retain(|name, _| ctx.cfg.before_advance.contains_key(name));
        if progress.remote != ctx.remote_name || progress.failures.is_empty() {
            state.before_advance = None;
        }
    }
}

/// A receiving machine may have removed its hook since it last advertised it.
/// Only requirements still active at the end of this incoming range matter.
fn requirements(ctx: &RoundCtx<'_>, from: &str, to: &str) -> Result<BTreeSet<String>> {
    use aigit_plugin_kit::git::trailers;
    let log = ctx.repo.checked(&[
        "log",
        "--reverse",
        "--topo-order",
        "--format=%B",
        "-z",
        "--extended-regexp",
        "--grep=^Aigit-Before-Advance(-Done)?: ",
        &format!("{from}..{to}"),
    ])?;
    let mut active = BTreeSet::new();
    for message in String::from_utf8_lossy(&log.stdout).split('\0') {
        for entry in trailers(message, "Aigit-Before-Advance") {
            let fields: Vec<_> = entry.split_whitespace().collect();
            if let [plugin, machine, key] = fields.as_slice()
                && *machine == ctx.main_info.machine
            {
                active.insert((plugin.to_string(), key.to_string()));
            }
        }
        for entry in trailers(message, "Aigit-Before-Advance-Done") {
            if let Some((plugin, key)) = entry.split_once(' ') {
                active.remove(&(plugin.to_owned(), key.to_owned()));
            }
        }
    }
    Ok(active.into_iter().map(|(name, _)| name).collect())
}

pub(crate) fn prepare(ctx: &RoundCtx<'_>, state: &mut State, from: &str, to: &str) -> Result<bool> {
    let required = requirements(ctx, from, to)?;
    let mut hooks = ctx.cfg.before_advance.clone();
    for name in required {
        hooks.insert(name, Policy::Required);
    }
    if hooks.is_empty() {
        return Ok(true);
    }
    let input = serde_json::to_vec(&json!({"version": 1, "from": from, "to": to}))?;
    let progress = state.before_advance.get_or_insert_with(|| BeforeAdvance {
        remote: ctx.remote_name.to_string(),
        failures: BTreeMap::new(),
    });
    let mut ready = true;
    for (name, policy) in &hooks {
        if !ctx.cfg.before_advance.contains_key(name) {
            let failure = progress.failures.entry(name.clone()).or_default();
            failure.blocked_since.get_or_insert(ctx.started_at);
            failure.detail =
                format!("本次同步需要本机的推进前操作，请恢复 aigit-{name} 的登记后再同步");
            ready = false;
            continue;
        }
        match invoke(ctx, name, &input) {
            Ok(()) => {
                progress.failures.remove(name);
            }
            Err(e) => {
                let failure = progress.failures.entry(name.clone()).or_default();
                failure.attempts = failure.attempts.saturating_add(1).min(MAX_ATTEMPTS);
                let required = *policy == Policy::Required;
                if required {
                    failure.skipped_since = None;
                } else {
                    failure.blocked_since = None;
                }
                if failure.attempts == MAX_ATTEMPTS && failure.skipped_since.is_none() {
                    failure.detail = e.message;
                    if required {
                        failure.blocked_since.get_or_insert(ctx.started_at);
                    }
                }
                ready &= !required && failure.attempts == MAX_ATTEMPTS;
            }
        }
    }
    if progress.failures.is_empty() {
        state.before_advance = None;
    }
    Ok(ready)
}

fn invoke(ctx: &RoundCtx<'_>, name: &str, input: &[u8]) -> Result<()> {
    let program = ctx.programs.find(ctx.repo, name)?;
    let mut command = aigit::command_with(&ctx.repo.common_dir, Some(program.as_os_str()));
    command
        .env("AIGIT_EXE", aigit::exe())
        .args(["before-advance", "--json"]);
    let output = run_with_timeout(&mut command, Some(input), Some(TIMEOUT))
        .map_err(|e| Error::new("before_advance", format!("无法运行：{e}")))?;
    let TimedOutput::Completed(output) = output else {
        return err("before_advance", "超过 10 秒未应答");
    };
    let reply = serde_json::from_slice::<Value>(&output.stdout);
    if output.status.success() && reply.as_ref().is_ok_and(|r| r["ok"] == true) {
        return Ok(());
    }
    let message = reply.as_ref().ok().and_then(|r| r["message"].as_str());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = message
        .or_else(|| (!stderr.trim().is_empty()).then(|| stderr.trim()))
        .unwrap_or("未收到 {\"ok\":true}");
    err("before_advance", format!("{detail}（{}）", output.status))
}

pub(crate) fn proceeded(ctx: &RoundCtx<'_>, state: &mut State) {
    if let Some(progress) = &mut state.before_advance {
        for failure in progress.failures.values_mut() {
            failure.attempts = 0;
            failure.skipped_since.get_or_insert(ctx.started_at);
        }
    }
}

impl BeforeAdvance {
    pub(crate) fn alarms<'a>(&'a self, remote: &'a str) -> impl Iterator<Item = Alarm> + 'a {
        self.failures.iter().filter_map(move |(plugin, failure)| {
            if self.remote != remote {
                return None;
            }
            let (since, text) = if let Some(since) = failure.blocked_since {
                (
                    since,
                    format!("本机主干等 aigit-{plugin} 确认后继续。{}", failure.detail),
                )
            } else {
                (
                    failure.skipped_since?,
                    format!(
                        "多机同步已继续，aigit-{plugin} 连续三轮未确认本机主干更新前的处理。{}",
                        failure.detail
                    ),
                )
            };
            Some(Alarm {
                kind: "before_advance",
                text,
                since,
            })
        })
    }
}
