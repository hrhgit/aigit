//! A private stdio app-server inherits the same directory and Codex config as exec.
use super::{Quota, QuotaWindow, remaining, subscription, unknown};
use aigit_host_kit::launch::native_program;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

pub(super) fn query(model: Option<&str>) -> Option<Quota> {
    let mut server = Command::new(native_program("codex").ok()?)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let reply = read_limits(server.stdin.take()?, BufReader::new(server.stdout.take()?));
    let _ = server.kill();
    let _ = server.wait();
    Some(snapshot(&reply?, model, aigit_plugin_kit::now() as u64))
}

fn read_limits(mut input: impl Write, mut output: impl BufRead) -> Option<Value> {
    let init = json!({"clientInfo":{"name":"aigit-agent","version":env!("CARGO_PKG_VERSION")}});
    rpc(&mut input, &mut output, 1, "initialize", init)?;
    writeln!(input, "{}", json!({"method":"initialized"})).ok()?;
    let account = rpc(
        &mut input,
        &mut output,
        2,
        "account/read",
        json!({"refreshToken":false}),
    )?;
    if account["account"]["type"] != "chatgpt" {
        return None;
    }
    let limits = rpc(
        &mut input,
        &mut output,
        3,
        "account/rateLimits/read",
        json!({"excludeResetCreditDetails":true}),
    )?;
    if let (Some(expected), Some(actual)) = (
        account["account"]["accountId"].as_str(),
        limits["accountId"].as_str(),
    ) && expected != actual
    {
        return None;
    }
    Some(limits)
}

fn rpc(
    input: &mut impl Write,
    output: &mut impl BufRead,
    id: u64,
    method: &str,
    params: Value,
) -> Option<Value> {
    writeln!(
        input,
        "{}",
        json!({"id":id,"method":method,"params":params})
    )
    .ok()?;
    input.flush().ok()?;
    for line in output.lines() {
        let mut msg: Value = serde_json::from_str(&line.ok()?).ok()?;
        if msg["id"] == id && msg.get("method").is_none() {
            return msg.get_mut("result").map(Value::take);
        }
    }
    None
}

fn bucket<'a>(limits: &'a Value, model: Option<&str>) -> Option<&'a Value> {
    let Some(map) = limits["rateLimitsByLimitId"]
        .as_object()
        .filter(|m| !m.is_empty())
    else {
        let single = limits.get("rateLimits")?;
        let id = single["limitId"].as_str().unwrap_or("codex");
        return (model == Some(id)
            || id == "codex" && !model.is_some_and(|m| m.ends_with("-spark")))
        .then_some(single);
    };
    if let Some(model) = model {
        if let Some(exact) = map.get(model) {
            return Some(exact);
        }
        if let Some(found) = map.values().find(|v| v["limitId"] == model) {
            return Some(found);
        }
        if model.ends_with("-spark") {
            return map.get("codex_bengalfox");
        }
    }
    map.get("codex")
}

pub(super) fn snapshot(limits: &Value, model: Option<&str>, now: u64) -> Quota {
    let partial = || unknown("direct", "partial", now);
    let Some(data) = bucket(limits, model) else {
        return partial();
    };
    if data["spendControlReached"] == true {
        return unknown("direct", "billing", now);
    }
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let w = &data[key];
        if w.is_null() {
            continue;
        }
        let Some(duration_secs) = w["windowDurationMins"]
            .as_u64()
            .filter(|m| *m > 0)
            .and_then(|m| m.checked_mul(60))
        else {
            return partial();
        };
        windows.push(QuotaWindow {
            duration_secs,
            remaining_percent: remaining(&w["usedPercent"]),
            reset_at: w["resetsAt"].as_u64(),
        });
    }
    let credits = &data["credits"];
    let can_spend = credits["unlimited"] == true || credits["hasCredits"] == true;
    let mut quota = subscription("direct", now, now, windows, can_spend);
    if limits["ordinaryUsageAllowed"] == false && quota.state == super::QuotaState::Available {
        return partial();
    }
    if limits["ordinaryUsageAllowed"] == true && data["limitId"] == "codex" {
        quota.state = super::QuotaState::Available;
        quota.reason = "ok".into();
        quota.reset_at = None;
    }
    quota
}

#[test]
fn stdio_only_requests_identity_and_usage_and_skips_notifications() {
    let replies = r#"{"id":1,"result":{}}
{"method":"account/rateLimits/updated","params":{}}
{"id":2,"result":{"account":{"type":"chatgpt"}}}
{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":105,"windowDurationMins":300,"resetsAt":500}}}}"#;
    let mut sent = Vec::new();
    let result = read_limits(&mut sent, replies.as_bytes()).unwrap();
    let calls: Vec<Value> = serde_json::Deserializer::from_slice(&sent)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "initialize",
            "initialized",
            "account/read",
            "account/rateLimits/read"
        ]
    );
    assert_eq!(calls[2]["params"]["refreshToken"], false);
    assert_eq!(
        snapshot(&result, None, 100).state,
        super::QuotaState::Exhausted
    );
}
