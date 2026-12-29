//! Magpie's kept report is the only network read. Pin each subscription to
//! its local login before considering windows, even when names coincide.
use super::{Quota, QuotaState, QuotaWindow, json_file, percent, routes, subscription, unknown};
use aigit_host_kit::recent::seconds;
use serde_json::Value;
use std::{path::Path, process::Command};
use toml_edit::Item;

const SOURCE: &str = "magpie";

pub(super) fn query(
    home: &Path,
    dir: &Path,
    addr: &str,
    provider: Option<&Item>,
    model: &str,
    now: u64,
) -> Option<Quota> {
    let catalog = crate::models::read(home)?;
    let names: Vec<_> = catalog.models.iter().map(|m| m.model.as_str()).collect();
    let providers = json_file(&dir.join("providers.json"))?;
    let settings = json_file(&dir.join("settings.json"))?;
    let logins = json_file(&dir.join("logins.json"));
    let headers = provider
        .and_then(|p| p.get("http_headers"))
        .and_then(Item::as_table_like);
    let header = |name: &str| {
        headers?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))?
            .1
            .as_str()
    };
    let pin = header("x-magpie-account");
    let key = provider
        .and_then(|p| p.get("experimental_bearer_token"))
        .and_then(Item::as_str);
    if provider.is_some_and(|p| p.get("env_key").is_some())
        || header("authorization").is_some()
        || key.is_some_and(|k| k != "magpie")
    {
        return Some(unknown(SOURCE, "caller_scope", now));
    }
    let report = kept(addr)?;
    let scope = routes::Scope {
        catalog: &names,
        providers: &providers,
        settings: &settings,
        logins: logins.as_ref().and_then(Value::as_array).map(Vec::as_slice),
        pin,
    };
    Some(evaluate(&scope, model, report["data"].as_array()?, now))
}

fn kept(addr: &str) -> Option<Value> {
    let reply = Command::new("curl")
        .args(["-q", "--silent", "--fail", "--noproxy", "*"])
        .arg(format!("http://{addr}/v1/magpie/quotas?kept=1&holds=0"))
        .output()
        .ok()?;
    if !reply.status.success() {
        return None;
    }
    serde_json::from_slice(&reply.stdout).ok()
}

pub(super) fn evaluate(scope: &routes::Scope<'_>, model: &str, rows: &[Value], now: u64) -> Quota {
    let choices = scope.choices(model);
    let mut results = Vec::new();
    for choice in choices {
        let reading = match choice {
            routes::Choice::Login { pin, credits } => {
                let mut matches = rows.iter().filter(|q| {
                    q["pin"] == pin && q["kind"] == "subscription" && q["provider"] == "codex"
                });
                matches
                    .next()
                    .filter(|_| matches.next().is_none())
                    .map(|row| account(row, credits, now))
            }
            routes::Choice::Key(provider) => {
                let at = rows
                    .iter()
                    .filter(|q| q["provider"] == provider && q["kind"] == "balance")
                    .filter_map(|q| timestamp(&q["readAt"]))
                    .min();
                at.map(|at| unknown(SOURCE, "balance_only", at))
            }
            routes::Choice::Unresolved => None,
        };
        results.push(reading.unwrap_or_else(|| unknown(SOURCE, "partial", now)));
    }
    combine(results, now)
}

fn combine(mut results: Vec<Quota>, now: u64) -> Quota {
    if results.len() == 1 {
        return results.remove(0);
    }
    let read_at = results.iter().map(|q| q.read_at).min().unwrap_or(now);
    let mut quota = unknown(SOURCE, "partial", read_at);
    quota.complete = !results.is_empty() && results.iter().all(|q| q.complete);
    if results.iter().any(|q| q.state == QuotaState::Available) {
        quota.state = QuotaState::Available;
        if quota.complete {
            quota.reason = "ok".into();
        }
    } else if quota.complete && results.iter().all(|q| q.state == QuotaState::Exhausted) {
        quota.state = QuotaState::Exhausted;
        quota.reason = "window_limit".into();
        if results.iter().all(|q| q.reset_at.is_some()) {
            quota.reset_at = results.iter().filter_map(|q| q.reset_at).min();
        }
    }
    quota.windows = results.into_iter().flat_map(|q| q.windows).collect();
    quota
}

fn account(row: &Value, allow_credits: bool, now: u64) -> Quota {
    let Some(at) = timestamp(&row["readAt"]) else {
        return unknown(SOURCE, "partial", now);
    };
    let partial = || unknown(SOURCE, "partial", at);
    if ["error", "readError", "from"]
        .iter()
        .any(|key| row[*key].as_str().is_some_and(|s| !s.is_empty()))
    {
        return partial();
    }
    let Some(spans) = row["windows"].as_array() else {
        return partial();
    };
    let mut windows = Vec::new();
    let mut covered = true;
    for w in spans {
        if w["aside"] == true {
            continue;
        }
        let duration_secs = match w["name"].as_str() {
            Some("5 hours" | "5h") => 18000,
            Some("7 days" | "7d") => 604800,
            _ => return partial(),
        };
        let remaining = percent(&w["remaining"]).or_else(|| super::remaining(&w["used"]));
        let reset_at = timestamp(&w["resetsAt"]);
        if reset_at.is_none() || !w["notReadSince"].is_null() {
            return partial();
        }
        if remaining == Some(0.0) && w["credits"] != true {
            covered = false;
        }
        windows.push(QuotaWindow {
            duration_secs,
            remaining_percent: remaining,
            reset_at,
        });
    }
    subscription(SOURCE, at, now, windows, allow_credits && covered)
}

// Go serializes local timestamps with an offset. Reuse the host's UTC parser.
fn timestamp(value: &Value) -> Option<u64> {
    if let Some(unix) = value.as_u64() {
        return Some(unix);
    }
    let text = value.as_str()?;
    if text.ends_with('Z') {
        return seconds(value)?.try_into().ok();
    }
    let (local, zone) = text.split_at_checked(text.len().checked_sub(6)?)?;
    let sign = match zone.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (hours, minutes) = zone[1..].split_once(':')?;
    let offset = hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60;
    (seconds(&Value::String(format!("{local}Z")))? - sign * offset)
        .try_into()
        .ok()
}
