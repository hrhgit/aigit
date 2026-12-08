//! 落地、撤回和退回主干请求的转发、取消与结果回传。

use super::{report_error, send_change};
use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::local::{Ask, Request};
use crate::machine::{LOCAL_SEQ, Machine, Report};
use serde_json::{Value, json};

const QUEUE_CHECKED: &str = "queue_checked";

/// `state.db` 丢失重建后首次同步：查本机活跃队列，把 `waiting` 且等本插件的项补回 `requests`
/// （记成 `sending`），免得等内核 `reaskAfter`（默认 10 分钟）或丢掉“已送出”标记。
pub fn recover_waiting(m: &Machine) -> Result<()> {
    if m.state.meta(QUEUE_CHECKED)?.is_some() {
        return Ok(());
    }
    let got = m.local(json!({"op": "queue", "all": false}))?;
    for e in got["entries"].as_array().into_iter().flatten() {
        recover_entry(m, e)?;
    }
    m.state.set_meta(QUEUE_CHECKED, "1")
}

/// 补记单条 `waiting`（应对断电丢掉 `pre-land` 最后一次写入）。
pub(super) fn recover_one_waiting(m: &Machine, entry: i64) -> Result<()> {
    let e = m.run.request(&json!({"op": "entry", "entry": entry}));
    if e["ok"] == true {
        recover_entry(m, &e)?;
    }
    Ok(())
}

fn recover_entry(m: &Machine, e: &Value) -> Result<()> {
    if e["state"] != "waiting" || e["detail"]["by"] != crate::NAME {
        return Ok(());
    }
    let Some(entry) = e["entry"].as_i64() else {
        return Ok(());
    };
    let change = e["change"].as_str().unwrap_or("");
    let version = e["version"].as_str().unwrap_or("");
    let reverts = e["reverts"].as_str().unwrap_or("");
    let rollback_to = e["to"].as_str().unwrap_or("");
    if reverts.is_empty() && rollback_to.is_empty() && (change.is_empty() || version.is_empty()) {
        return Ok(());
    }
    m.state.recover_request(Ask {
        entry,
        change,
        version,
        reverts,
        rollback_to,
        who: "",
    })?;
    Ok(())
}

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
    let mut server_shown = show_on_server(link, &r.change)?;
    if !version_on_server(server_shown.as_ref(), &r.version) {
        if server_ahead_of(m, &r.change, server_shown.as_ref(), &r.version)? {
            let why = "要落地的这一版没有送到服务器，且服务器上已有更新的版本（无法倒序补发），请再请求落地一次";
            m.state
                .move_request(r.entry, &r.version, &r.state, "denied", None, why)?;
            return Ok(false);
        }
        let mut report = Report::default();
        m.state.note_dirty(
            "up_dirty",
            std::slice::from_ref(&r.change),
            LOCAL_SEQ,
            m.state.seq(LOCAL_SEQ)?,
        )?;
        let shown = batch::local(m, std::slice::from_ref(&r.change))?;
        send_change(m, link, &r.change, &shown[0], false, &mut report)?;
        server_shown = show_on_server(link, &r.change)?;
    }
    if !version_on_server(server_shown.as_ref(), &r.version) {
        let why = "要落地的这一版没能送到服务器，请再请求落地一次";
        m.state
            .move_request(r.entry, &r.version, &r.state, "denied", None, why)?;
        return Ok(false);
    }
    // 服务器上已经排着或落了；送过、回答丢了的，或服务器记录的请求号就是本条的
    // （哪怕 state.db 丢掉 `sending` 回到 `new`、且请求号过了 7 天也一样）：不再排一次。
    let tried = r.state == "sending";
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = format!("up/{id}/{}/{}", r.entry, r.version);
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some((to, entry)) =
        already_asked_from(server_shown.as_ref(), &r.version, tried, expected_rid)
    {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    // 先记下“送过了”，再送：回答丢了，下次凭它认下服务器上的那一条。
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    let req = json!({
        "op": "enqueue", "change": r.change, "version": r.version,
        "message": asked["message"].as_str().unwrap_or(""),
        "files": asked["files"].as_i64().unwrap_or(0),
        "request_id": req_id,
    });
    finish_send(m, link, r, req, "落地")
}

/// 服务器上这个改动的 `all_versions` 里是否已经有 `version`。
fn version_on_server(shown: Option<&Value>, version: &str) -> bool {
    let Some(shown) = shown else {
        return false;
    };
    shown["all_versions"]
        .as_array()
        .is_some_and(|all| all.iter().any(|v| v["commit"] == version))
}

/// 服务器最新一版在本机版本历史里是否已经严于 `version`（此时不能把旧版再 publish 上去，
/// 否则内核按插入顺序给旧版更高的 `seq` 会把服务器最新一版倒退）。
fn server_ahead_of(
    m: &Machine,
    change: &str,
    server_shown: Option<&Value>,
    version: &str,
) -> Result<bool> {
    let Some(srv_latest) = server_shown.and_then(|s| s["version"]["commit"].as_str()) else {
        return Ok(false);
    };
    let local = m.local(json!({"op": "show", "id": change}))?;
    let commits: Vec<&str> = local["all_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["commit"].as_str())
        .collect();
    let srv_idx = commits.iter().position(|c| *c == srv_latest);
    let req_idx = commits.iter().position(|c| *c == version);
    Ok(matches!((srv_idx, req_idx), (Some(s), Some(q)) if s > q))
}

/// 转发单次撤回请求（带本机发起人 `who`）。
fn send_revert(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let tried = r.state == "sending";
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = format!("up/rev/{id}/{}/{}", r.entry, r.reverts);
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some((to, entry)) = already_asked_revert(link, r, tried, expected_rid)? {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    let mut req = json!({
        "op": "revert",
        "landing": r.reverts,
        "message": asked["message"].as_str().unwrap_or(""),
        "request_id": req_id,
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
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = format!("up/rb/{id}/{}/{}", r.entry, r.rollback_to);
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some((to, entry)) = already_asked_rollback(link, &r.rollback_to, tried, expected_rid)? {
        m.state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        return Ok(true);
    }
    if !tried {
        m.state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?;
    }
    let mut req = json!({
        "op": "revert",
        "to": r.rollback_to,
        "message": asked["message"].as_str().unwrap_or(""),
        "request_id": req_id,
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

/// 从已取回的服务器 `show` 判断这一版是否已落或已排队。`tried`（送过、没收到回答）
/// 或服务器最后一条请求的 `request_id` 就是本条时，不论状态都认下；否则只认还在排的。
fn already_asked_from(
    shown: Option<&Value>,
    version: &str,
    tried: bool,
    expected_request_id: Option<&str>,
) -> Option<(&'static str, Option<i64>)> {
    let shown = shown?;
    let landed = shown["landed"].as_array().cloned().unwrap_or_default();
    if landed
        .iter()
        .any(|l| l["version"] == version && l["reverted"].is_null())
    {
        return Some(("landed", None));
    }
    let last = last_entry_for(shown, version)?;
    let same_req = expected_request_id.is_some_and(|rid| last["request_id"].as_str() == Some(rid));
    (is_active_entry(last) || tried || same_req).then(|| ("sent", last["entry"].as_i64()))
}

fn already_asked_revert(
    link: &mut dyn Link,
    r: &Request,
    tried: bool,
    expected_request_id: Option<&str>,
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
        let same_req =
            expected_request_id.is_some_and(|rid| last["request_id"].as_str() == Some(rid));
        if last["reverts"] == r.reverts.as_str() && (is_active_entry(last) || tried || same_req) {
            return Ok(Some(("sent", last["entry"].as_i64())));
        }
    }
    find_server_queue_entry(link, tried, expected_request_id, |e| {
        e["reverts"] == r.reverts.as_str()
    })
    .map(|entry| entry.map(|id| ("sent", Some(id))))
}

fn already_asked_rollback(
    link: &mut dyn Link,
    target: &str,
    tried: bool,
    expected_request_id: Option<&str>,
) -> Result<Option<(&'static str, Option<i64>)>> {
    find_server_queue_entry(link, tried, expected_request_id, |e| e["to"] == target)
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
    expected_request_id: Option<&str>,
    pred: impl Fn(&Value) -> bool,
) -> Result<Option<i64>> {
    let said = link
        .call(json!({"op": "queue", "all": include_finished || expected_request_id.is_some()}))?;
    let got = crate::machine::checked(said)?;
    let found = got["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|e| {
            pred(e)
                && (include_finished
                    || is_active_entry(e)
                    || expected_request_id.is_some_and(|rid| e["request_id"].as_str() == Some(rid)))
        })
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
            None if !item.reverts.is_empty() => find_server_queue_entry(link, true, None, |e| {
                e["reverts"] == item.reverts.as_str()
            })?,
            None if !item.rollback_to.is_empty() => {
                find_server_queue_entry(link, true, None, |e| e["to"] == item.rollback_to.as_str())?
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

/// 看服务器上排着的请求有没有结果：落了记下；`canceled` 本机也取消；`noop` 在主干追上后
/// 让本机自然结成 `noop`；`rejected` 才照抄原因退回。
pub fn check_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    forward_cancels(m, link)?;
    let mut count = 0;
    let mut need_follow_main = false;
    for r in m.state.requests(&["sent"])? {
        let Some(entry) = r.server_entry else {
            continue;
        };
        let said = link.call(json!({"op": "entry", "entry": entry}))?;
        let Ok(e) = answer(&said) else { continue };
        match e["state"].as_str() {
            Some("landed") => {
                let next = if r.is_rollback() {
                    "settling"
                } else {
                    "landed"
                };
                m.state
                    .move_request(r.entry, &r.version, "sent", next, None, "")?;
                need_follow_main = true;
                count += 1;
            }
            Some("noop") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "noop", None, "")?;
                need_follow_main = true;
                count += 1;
            }
            Some("canceled") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "canceling", None, "")?;
                count += 1;
            }
            Some("rejected") => {
                let reason = denial(e);
                m.state
                    .move_request(r.entry, &r.version, "sent", "denied", None, &reason)?;
                count += 1;
            }
            _ => {}
        }
    }
    // 刚见到新落地或 noop 时补跟一次主干，保证本机队列能立刻认出落地或自然结成 noop。
    if need_follow_main {
        m.server_main = None;
        let _ = crate::down::follow_main(m, link)?;
    }
    for r in m.state.requests(&["canceling"])? {
        let entry = r.entry.to_string();
        let said = m.run.aigit(&["queue", "cancel", &entry, "--json"]);
        if said["ok"] == true {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "服务器取消了",
            )?;
        }
    }
    for (from, to) in [("settling", "landed"), ("noop", "told"), ("denied", "told")] {
        for r in m.state.requests(&[from])? {
            let entry = r.entry.to_string();
            let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
            let state = said["entry"]["state"].as_str().or(said["state"].as_str());
            if said["ok"] == true && state.is_some_and(|s| s != "waiting" && s != "queued") {
                m.state
                    .move_request(r.entry, &r.version, from, to, None, &r.reason)?;
            }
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
