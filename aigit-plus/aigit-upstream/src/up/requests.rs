//! 落地、撤回和退回主干请求的转发、取消与结果回传。

use super::{report_error, send_change};
use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::local::Request;
use crate::machine::{LOCAL_SEQ, Machine, Report};
use serde_json::{Value, json};

/// 把还没送上去的落地/撤回/退回请求送到服务器排队。请求号用本机队列的号和目标，重发不会排两次。
pub fn send_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    forward_cancels(m, link)?;
    let mut count = 0;
    for r in m.state.requests(&["new", "sending"])? {
        let sent = if r.is_revert() {
            send_revert(m, link, &r)?
        } else if r.is_rollback() {
            send_rollback(m, link, &r)?
        } else {
            send_landing(m, link, &r)?
        };
        if sent {
            count += 1;
        }
    }
    Ok(count)
}

fn send_landing(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let mut report = Report::default();
    let sent = m.state.sent(&r.change)?.map(|s| s.0);
    if sent.as_deref() != Some(r.version.as_str()) {
        m.state.note_dirty(
            "up_dirty",
            std::slice::from_ref(&r.change),
            LOCAL_SEQ,
            m.state.seq(LOCAL_SEQ)?,
        )?;
        let shown = batch::local(m, std::slice::from_ref(&r.change))?;
        send_change(m, link, &r.change, &shown[0], false, &mut report)?;
    }
    if m.state.sent(&r.change)?.map(|s| s.0).as_deref() != Some(r.version.as_str()) {
        let why =
            "要落地的这一版不是送到服务器上的最新一版（之后又记了新的版本），请再请求落地一次";
        m.state
            .move_request(r.entry, &r.version, &r.state, "denied", None, why)?;
        return Ok(false);
    }
    // 服务器上已经排着或落了；送过、回答丢了的，也认下它已经有的结果
    // （请求号过了服务器保存的 7 天也一样）：不再排一次。
    let tried = r.state == "sending";
    if let Some((to, entry)) = already_asked(link, &r.change, &r.version, tried)? {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    // 先记下“送过了”，再送：回答丢了，下次凭它认下服务器上的那一条。
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let id = m.machine_id()?.unwrap_or_default();
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    let req = json!({
        "op": "enqueue", "change": r.change, "version": r.version,
        "message": asked["message"].as_str().unwrap_or(""),
        "files": asked["files"].as_i64().unwrap_or(0),
        "request_id": format!("up/{id}/{}/{}", r.entry, r.version),
    });
    finish_send(m, link, r, req, "落地")
}

/// 转发单次撤回请求（带本机发起人 `who`）。
fn send_revert(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let tried = r.state == "sending";
    if let Some((to, entry)) = already_asked_revert(link, r, tried)? {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let id = m.machine_id()?.unwrap_or_default();
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    let mut req = json!({
        "op": "revert",
        "landing": r.reverts,
        "message": asked["message"].as_str().unwrap_or(""),
        "request_id": format!("up/rev/{id}/{}/{}", r.entry, r.reverts),
    });
    attach_who(&mut req, &r.who);
    finish_send(m, link, r, req, "撤回")
}

/// 转发退回主干请求（`revert --to`，带本机发起人 `who`）。
/// 只有服务器主干仍在发起时见到的 `upto` 上才转发，免得误退本机还没看到的新落地。
fn send_rollback(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let tried = r.state == "sending";
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    if !tried
        && let (Some(upto), Some(srv)) = (asked["upto"].as_str(), m.server_main.as_deref())
        && srv != upto
    {
        let short = aigit_plugin_kit::short_id;
        let why = format!(
            "服务器主干已经前进到 {}，和发起退回时本机看到的主干 {} 不同，为免误退还没看到的落地，先同步再重新运行 aigit revert --to",
            short(srv),
            short(upto)
        );
        m.state
            .move_request(r.entry, &r.version, &r.state, "denied", None, &why)?;
        return Ok(false);
    }
    if let Some((to, entry)) = already_asked_rollback(link, &r.rollback_to, tried)? {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let id = m.machine_id()?.unwrap_or_default();
    let mut req = json!({
        "op": "revert",
        "to": r.rollback_to,
        "message": asked["message"].as_str().unwrap_or(""),
        "request_id": format!("up/rb/{id}/{}/{}", r.entry, r.rollback_to),
    });
    attach_who(&mut req, &r.who);
    finish_send(m, link, r, req, "退回")
}

fn attach_who(req: &mut Value, raw_who: &str) {
    if !raw_who.is_empty()
        && let Ok(who) = serde_json::from_str::<Value>(raw_who)
        && who.is_object()
    {
        req["who"] = who;
    }
}

fn finish_send(
    m: &Machine,
    link: &mut dyn Link,
    r: &Request,
    req: Value,
    label: &str,
) -> Result<bool> {
    let said = link.call(req)?;
    match answer(&said) {
        Ok(v) => {
            let entry = v["entry"].as_i64();
            m.state
                .move_request(r.entry, &r.version, "sending", "sent", entry, "")?;
            Ok(true)
        }
        Err((code, msg)) => {
            let why = format!("服务器不收这个{label}请求（{code}）：{msg}");
            m.state
                .move_request(r.entry, &r.version, "sending", "denied", None, &why)?;
            Ok(false)
        }
    }
}

/// 服务器上这一版的请求：已经落了（`landed`），或者服务器上这个改动最后一条
/// 请求就是这一版、还在排（`sent` 和它的号）。`tried`（送过、没收到回答）时
/// 那一条已经有了结果也认下（`sent`，结果下面照常查）；没送过时，结束了的旧
/// 请求是以前那次的，不认。只问一次 `show`，不随队列长短变。
fn already_asked(
    link: &mut dyn Link,
    change: &str,
    version: &str,
    tried: bool,
) -> Result<Option<(&'static str, Option<i64>)>> {
    let Some(shown) = show_on_server(link, change)? else {
        return Ok(None);
    };
    let landed = shown["landed"].as_array().cloned().unwrap_or_default();
    if landed
        .iter()
        .any(|l| l["version"] == version && l["reverted"].is_null())
    {
        return Ok(Some(("landed", None)));
    }
    let Some(last) = last_entry_for(&shown, version) else {
        return Ok(None);
    };
    Ok((is_active_entry(last) || tried).then(|| ("sent", last["entry"].as_i64())))
}

fn already_asked_revert(
    link: &mut dyn Link,
    r: &Request,
    tried: bool,
) -> Result<Option<(&'static str, Option<i64>)>> {
    if !r.change.is_empty()
        && let Some(shown) = show_on_server(link, &r.change)?
    {
        let landed = shown["landed"].as_array().cloned().unwrap_or_default();
        if landed
            .iter()
            .any(|l| l["main"] == r.reverts.as_str() && !l["reverted"].is_null())
        {
            return Ok(Some(("landed", None)));
        }
        let last = &shown["queue"];
        if last["reverts"] == r.reverts.as_str() && (is_active_entry(last) || tried) {
            return Ok(Some(("sent", last["entry"].as_i64())));
        }
    }
    find_server_queue_entry(link, tried, |e| e["reverts"] == r.reverts.as_str())
        .map(|entry| entry.map(|id| ("sent", Some(id))))
}

fn already_asked_rollback(
    link: &mut dyn Link,
    target: &str,
    tried: bool,
) -> Result<Option<(&'static str, Option<i64>)>> {
    find_server_queue_entry(link, tried, |e| e["to"] == target)
        .map(|entry| entry.map(|id| ("sent", Some(id))))
}

fn is_active_entry(e: &Value) -> bool {
    matches!(
        e["state"].as_str(),
        Some("queued" | "asking" | "landing" | "waiting")
    )
}

fn find_server_queue_entry(
    link: &mut dyn Link,
    include_finished: bool,
    pred: impl Fn(&Value) -> bool,
) -> Result<Option<i64>> {
    let said = link.call(json!({"op": "queue", "all": include_finished}))?;
    let got = crate::machine::checked(said)?;
    let found = got["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|e| pred(e) && (include_finished || is_active_entry(e)))
        .and_then(|e| e["entry"].as_i64());
    Ok(found)
}

/// 服务器上的 `show`；服务器上还没有这个改动时是 `None`。
fn show_on_server(link: &mut dyn Link, change: &str) -> Result<Option<Value>> {
    let said = link.call(json!({"op": "show", "id": change}))?;
    match answer(&said) {
        Ok(_) => Ok(Some(said)),
        Err((code, _)) if code == "not_found" => Ok(None),
        Err(_) => report_error(&said),
    }
}

/// 服务器上这个改动最后一条请求，是这一版的落地请求（不是撤回、退回）时。
/// 一个改动在服务器上同时最多排着一条，所以排着的一定是最后一条。
fn last_entry_for<'a>(shown: &'a Value, version: &str) -> Option<&'a Value> {
    let last = &shown["queue"];
    let mine = last["version"] == version && last["reverts"].is_null() && last["to"].is_null();
    mine.then_some(last)
}

/// 在服务器上取消排队号 `entry`（改动 `change` 的 `version` 那一版，或撤回/退回）。取消晚了
/// （服务器已经在落、或者落了）：以服务器的主干为准，记一条警报
/// `cancel_late:<目标>`，不当成取消了。
fn cancel_on_server(
    m: &Machine,
    link: &mut dyn Link,
    entry: i64,
    change: &str,
    version: &str,
    reverts: &str,
    rollback_to: &str,
) -> Result<()> {
    let req = json!({"op": "cancel", "entry": entry, "request_id": format!("up/cancel/{entry}")});
    let said = link.call(req)?;
    match answer(&said) {
        Ok(v) if matches!(v["state"].as_str(), Some("landing" | "landed")) => {
            let short = aigit_plugin_kit::short_id;
            let (kind, text) = if !reverts.is_empty() {
                let l = short(reverts);
                (
                    format!("cancel_late:revert@{l}"),
                    format!(
                        "本机取消了撤回 {l} 的请求，但服务器上的请求 {entry} 已经在落地或落了：以服务器的主干为准"
                    ),
                )
            } else if !rollback_to.is_empty() {
                let t = short(rollback_to);
                (
                    format!("cancel_late:to@{t}"),
                    format!(
                        "本机取消了退回到 {t} 的请求，但服务器上的请求 {entry} 已经在落地或落了：以服务器的主干为准"
                    ),
                )
            } else {
                let (c, v) = (short(change), short(version));
                (
                    format!("cancel_late:{c}@{v}"),
                    format!(
                        "本机取消了改动 {c} 这一版 {v} 的落地请求，但服务器上的请求 {entry} 已经在落地或落了：以服务器的主干为准，要撤回请在服务器上 aigit revert"
                    ),
                )
            };
            m.state.alarm(&kind, &text, aigit_plugin_kit::now())
        }
        Ok(_) => Ok(()),
        Err(_) if said["error"] == "not_found" => Ok(()),
        Err(_) => report_error(&said),
    }
}

/// 本机原位换掉的旧版本、送过但不知道号的取消：到服务器上找到号再取消，免得旧版还能落地。
fn cancel_superseded(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    for item in m.state.superseded()? {
        let target = match item.server_entry {
            Some(se) => Some(se),
            None if !item.reverts.is_empty() => {
                find_server_queue_entry(link, true, |e| e["reverts"] == item.reverts.as_str())?
            }
            None if !item.rollback_to.is_empty() => {
                find_server_queue_entry(link, true, |e| e["to"] == item.rollback_to.as_str())?
            }
            None => show_on_server(link, &item.change)?
                .and_then(|shown| last_entry_for(&shown, &item.version)?["entry"].as_i64()),
        };
        if let Some(se) = target {
            cancel_on_server(
                m,
                link,
                se,
                &item.change,
                &item.version,
                &item.reverts,
                &item.rollback_to,
            )?;
        }
        m.state.clear_superseded(item.id)?;
    }
    Ok(())
}

/// 本机取消或原位换掉版本的请求：已经送上去的，服务器上也取消。
fn forward_cancels(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    for r in m.state.requests(&["new", "sending", "sent"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            continue;
        }
        let canceled = local["state"] == "canceled" && local["version"] == r.version.as_str();
        let replaced = local["version"]
            .as_str()
            .is_some_and(|v| v != r.version.as_str());
        if !canceled && !replaced {
            continue;
        }
        match r.server_entry.filter(|_| r.state == "sent") {
            Some(entry) => cancel_on_server(
                m,
                link,
                entry,
                &r.change,
                &r.version,
                &r.reverts,
                &r.rollback_to,
            )?,
            // 送过、没收到回答：服务器上可能排着，下面找到号再取消。
            None if r.state == "sending" || replaced => {
                m.state
                    .note_superseded(&r.change, &r.version, &r.reverts, &r.rollback_to, None)?
            }
            None => {}
        }
        let why = if replaced {
            "本机换了新版本"
        } else {
            "本机取消了"
        };
        m.state
            .move_request(r.entry, &r.version, &r.state, "canceled", None, why)?;
    }
    cancel_superseded(m, link)?;
    Ok(())
}

/// 看服务器上排着的请求有没有结果：落了记下；没落就让本机重问，这次照抄原因不放行。
pub fn check_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    forward_cancels(m, link)?;
    let mut count = 0;
    let mut any_landed = false;
    for r in m.state.requests(&["sent"])? {
        let Some(entry) = r.server_entry else {
            continue;
        };
        let said = link.call(json!({"op": "entry", "entry": entry}))?;
        let Ok(e) = answer(&said) else { continue };
        let reason = denial(e);
        match e["state"].as_str() {
            Some("landed") => {
                let next = if r.is_rollback() {
                    "settling"
                } else {
                    "landed"
                };
                m.state
                    .move_request(r.entry, &r.version, "sent", next, None, "")?;
                any_landed = true;
                count += 1;
            }
            Some("rejected" | "noop" | "canceled") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "denied", None, &reason)?;
                count += 1;
            }
            _ => {}
        }
    }
    // 刚在 check_requests 里见到新落地时补跟一次主干，保证本机队列立刻认出落地/退回。
    if any_landed {
        m.server_main = None;
        let _ = crate::down::follow_main(m, link)?;
    }
    for r in m.state.requests(&["settling"])? {
        let entry = r.entry.to_string();
        let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
        let state = said["entry"]["state"].as_str().or(said["state"].as_str());
        if said["ok"] == true && state.is_some_and(|s| s != "waiting" && s != "queued") {
            m.state
                .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
        }
    }
    for r in m.state.requests(&["denied"])? {
        let entry = r.entry.to_string();
        let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
        let state = said["entry"]["state"].as_str().or(said["state"].as_str());
        // 本机这条已经不在等了（被取消、或者已经照抄过）：不用再告诉它。
        if said["ok"] == true && state.is_some_and(|s| s != "waiting" && s != "queued") {
            m.state
                .move_request(r.entry, &r.version, "denied", "told", None, &r.reason)?;
        }
    }
    Ok(count)
}

/// 服务器没落的原因，照抄它的话。
fn denial(e: &Value) -> String {
    let detail = &e["detail"];
    if let Some(msg) = detail["message"].as_str().filter(|s| !s.is_empty()) {
        return msg.to_string();
    }
    let reason = e["reason"].as_str().unwrap_or("");
    match detail {
        Value::Null => format!("服务器没有落地：{reason}"),
        d => format!("服务器没有落地：{reason} {d}"),
    }
}
