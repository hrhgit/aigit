//! 请求取消转发与结果收尾：只按精确 `request_id` 取消，并发改版下不误杀新版，
//! 服务器落了又被撤回/退回时不让本机条目永久卡在 `waiting`。

use super::{
    find_server_queue_entry_by_rid, local_target_matches, request_id, request_id_of, show_on_server,
};
use crate::Result;
use crate::link::{Link, answer};
use crate::machine::Machine;
use crate::up::report_error;
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};

/// 服务器上未命中 `request_id`、又可能仍在路上的 `superseded` 记录保留宽限期（秒），
/// 防止旧连接已派生的 `aigit request` 子进程晚到落库后漏取消。
const SUPERSEDED_KEEP_SECS: i64 = 600;

/// 核对服务器 `entry` 的 `request_id` 确属本请求后再取消：若已被新版原位顶替或属于他机，
/// 绝不误杀也不记假 `cancel_late`。
#[allow(clippy::too_many_arguments)]
fn cancel_if_ours(
    m: &Machine,
    link: &mut dyn Link,
    entry: i64,
    expected_rid: Option<&str>,
    change: &str,
    version: &str,
    reverts: &str,
    rollback_to: &str,
) -> Result<()> {
    if let Some(rid) = expected_rid {
        let said = link.call(json!({"op": "entry", "entry": entry}))?;
        match answer(&said) {
            Ok(e) => {
                if e["request_id"].as_str() != Some(rid) {
                    return Ok(());
                }
                if matches!(e["state"].as_str(), Some("canceled" | "rejected" | "noop")) {
                    return Ok(());
                }
            }
            Err((code, _)) if code == "not_found" => return Ok(()),
            Err(_) => return report_error(&said),
        }
    }
    cancel_on_server(m, link, entry, change, version, reverts, rollback_to)
}

/// 在服务器上取消排队号 `entry`。取消晚了（服务器已经在落或落了）：以服务器的主干为准，
/// 记一条警报 `cancel_late:<目标>`，不当成取消了。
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

/// 本机原位换掉或送出未获答复后取消的旧请求：只按精确 `request_id` 找到并取消；
/// 认不出、又可能还在路上的，宽限期内不贸然清掉 `superseded`。
pub(super) fn cancel_superseded(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let id = m.machine_id()?.unwrap_or_default();
    let now = aigit_plugin_kit::now();
    for item in m.state.superseded()? {
        let expected_rid = (!id.is_empty() && item.local_entry > 0).then(|| {
            request_id(
                &id,
                item.local_entry,
                &item.version,
                &item.reverts,
                &item.rollback_to,
            )
        });
        if let Some(se) = item.server_entry {
            cancel_if_ours(
                m,
                link,
                se,
                expected_rid.as_deref(),
                &item.change,
                &item.version,
                &item.reverts,
                &item.rollback_to,
            )?;
            m.state.clear_superseded(item.id)?;
            continue;
        }
        let Some(rid) = expected_rid else {
            // 过渡旧库没有 local_entry，无法按 request_id 认出，绝不盲猜误杀。
            m.state.clear_superseded(item.id)?;
            continue;
        };
        let found = if item.reverts.is_empty() && item.rollback_to.is_empty() {
            match show_on_server(link, &item.change)? {
                Some(shown) if shown["queue"]["request_id"].as_str() == Some(rid.as_str()) => {
                    shown["queue"]["entry"].as_i64()
                }
                Some(shown) if !shown["queue"].is_null() => {
                    find_server_queue_entry_by_rid(link, &rid)?
                }
                _ => None,
            }
        } else {
            find_server_queue_entry_by_rid(link, &rid)?
        };
        if let Some(se) = found {
            cancel_if_ours(
                m,
                link,
                se,
                Some(&rid),
                &item.change,
                &item.version,
                &item.reverts,
                &item.rollback_to,
            )?;
            m.state.clear_superseded(item.id)?;
        } else if item.created == 0 || now.saturating_sub(item.created) >= SUPERSEDED_KEEP_SECS {
            m.state.clear_superseded(item.id)?;
        }
    }
    Ok(())
}

/// 本机取消或原位换掉版本的请求：已经送上去的，服务器上也按 `request_id` 取消；
/// 从未送出（`new`）的不记 `superseded`（M9 第 3 点）。
pub(super) fn forward_cancels(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let id = m.machine_id()?.unwrap_or_default();
    for r in m.state.requests(&["new", "sending", "sent"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            continue;
        }
        let target_same = local_target_matches(&local, &r);
        let canceled = local["state"] == "canceled" && target_same;
        let replaced = !target_same;
        if !canceled && !replaced {
            continue;
        }
        match r.server_entry.filter(|_| r.state == "sent") {
            Some(entry) => cancel_if_ours(
                m,
                link,
                entry,
                request_id_of(&id, &r).as_deref(),
                &r.change,
                &r.version,
                &r.reverts,
                &r.rollback_to,
            )?,
            // 只有真正送过（`sending`/`sent`）但不知道号的才记进 `superseded`，`new` 绝不记。
            None if matches!(r.state.as_str(), "sending" | "sent") => {
                m.state.note_superseded(
                    r.entry,
                    &r.change,
                    &r.version,
                    &r.reverts,
                    &r.rollback_to,
                    None,
                )?;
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

/// 看服务器上排着的请求有没有结果：落了先记 `settling` 跟上主干再核对本机条目（S7）；
/// `canceled` 或被服务器原位顶替的本机也取消（S3）；`noop` 在主干追上后自然结成 `noop`；
/// `rejected` 照抄原因退回。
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
        // 服务器上这一条已被更新版本原位顶替：旧请求当作被顶替，绝不把新版的结果张冠李戴。
        if r.is_land() && !local_target_matches(e, &r) {
            m.state
                .move_request(r.entry, &r.version, "sent", "canceling", None, "")?;
            count += 1;
            continue;
        }
        match e["state"].as_str() {
            Some("landed") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "settling", None, "")?;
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
    if need_follow_main {
        m.server_main = None;
        let _ = crate::down::follow_main(m, link)?;
    }
    finish_canceling(m)?;
    finish_settling(m, link, need_follow_main)?;
    retry_waiting(m)?;
    Ok(count)
}

/// S3：`canceling` 先查本机条目，版本已变绝不取消，已结束的直接收掉不永远停在 `canceling`。
fn finish_canceling(m: &Machine) -> Result<()> {
    for r in m.state.requests(&["canceling"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            if local["error"] == "not_found" {
                m.state.move_request(
                    r.entry,
                    &r.version,
                    "canceling",
                    "canceled",
                    None,
                    "本机队列里已没有这条请求",
                )?;
            }
            continue;
        }
        if !local_target_matches(&local, &r) {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "本机已换了新版本",
            )?;
            continue;
        }
        let local_state = local["state"].as_str().unwrap_or("");
        if matches!(local_state, "canceled" | "landed" | "rejected" | "noop") {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "本机请求已结束",
            )?;
            continue;
        }
        let entry = r.entry.to_string();
        let said = m.run.aigit(&["queue", "cancel", &entry, "--json"]);
        let after = said["state"].as_str().unwrap_or("");
        if said["ok"] == true || matches!(after, "canceled" | "landed" | "rejected" | "noop") {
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
    Ok(())
}

/// S7：核对服务器已落地的请求（`settling`）：本机已结束直接记成 `landed`；
/// 若本机主干已追上服务器主干、本机条目却仍留在队里（说明服务器落地后又被撤回或退回），
/// 退回主干类请求交本机 `retry` 自然收尾，其余改为 `denied` 给出明确原因并收尾。
fn finish_settling(m: &mut Machine, link: &mut dyn Link, followed: bool) -> Result<()> {
    let settling = m.state.requests(&["settling"])?;
    if settling.is_empty() {
        return Ok(());
    }
    if !followed {
        let any_still_in_line = settling.iter().any(|r| {
            let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
            local["ok"] == true
                && local_target_matches(&local, r)
                && matches!(
                    local["state"].as_str(),
                    Some("waiting" | "queued" | "asking")
                )
        });
        if any_still_in_line {
            m.server_main = None;
            let _ = crate::down::follow_main(m, link)?;
        }
    }
    let caught_up = match (m.run.rev(MAIN_REF)?, m.run.rev(crate::up::UPSTREAM_MAIN)?) {
        (Some(loc), Some(srv)) => loc == srv || m.run.is_ancestor(&srv, &loc)?,
        _ => false,
    };
    for r in settling {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            if local["error"] == "not_found" {
                m.state
                    .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            }
            continue;
        }
        if !local_target_matches(&local, &r) {
            m.state
                .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            continue;
        }
        match local["state"].as_str() {
            Some("landed" | "canceled" | "rejected" | "noop") => {
                m.state
                    .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            }
            Some("waiting" | "queued" | "asking") if caught_up => {
                if r.is_rollback() {
                    if local["state"] == "waiting" {
                        let entry = r.entry.to_string();
                        let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
                        let state = said["entry"]["state"].as_str().or(said["state"].as_str());
                        if said["ok"] == true
                            && state.is_some_and(|s| s != "waiting" && s != "queued")
                        {
                            m.state.move_request(
                                r.entry, &r.version, "settling", "landed", None, "",
                            )?;
                        }
                    }
                } else {
                    let why = "服务器已落地但随后被撤回或退回，请同步后按需重新请求";
                    m.state
                        .move_request(r.entry, &r.version, "settling", "denied", None, why)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn retry_waiting(m: &Machine) -> Result<()> {
    for (from, to) in [("noop", "told"), ("denied", "told")] {
        for r in m.state.requests(&[from])? {
            let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
            if local["ok"] == true && !local_target_matches(&local, &r) {
                m.state
                    .move_request(r.entry, &r.version, from, to, None, &r.reason)?;
                continue;
            }
            let entry = r.entry.to_string();
            let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
            let state = said["entry"]["state"].as_str().or(said["state"].as_str());
            if said["ok"] == true && state.is_some_and(|s| s != "waiting" && s != "queued") {
                m.state
                    .move_request(r.entry, &r.version, from, to, None, &r.reason)?;
            }
        }
    }
    Ok(())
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
