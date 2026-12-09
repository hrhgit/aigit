//! 落地、撤回和退回主干请求的恢复与转发。
//!
//! 服务器排队记录持久化保存 `request_id`（`docs/core/merge.md`），本机一律只认精确的
//! `request_id == up/<机器>/<号>/<目标>`，不再按“版本 + 是否送过”或裸 `reverts`/`to` 猜测。

mod cancel;
mod cancel_rpc;
mod settle;

pub use cancel_rpc::{
    CancelServerOutcome, CancelTarget, cancel_request_on_server, find_and_cancel_on_server,
    late_cancel_reason, shared_cancel_reason,
};
pub use settle::check_requests;

use super::{report_error, send_change};
use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::local::{Ask, Request};
use crate::machine::{LOCAL_SEQ, Machine, Report};
use serde_json::{Value, json};
use std::collections::HashMap;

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

/// 统一生成请求的精确 `request_id`：`up/<机器>/<号>/<目标>`。
pub(super) fn request_id(
    machine_id: &str,
    entry: i64,
    version: &str,
    reverts: &str,
    rollback_to: &str,
) -> String {
    if !reverts.is_empty() {
        format!("up/rev/{machine_id}/{entry}/{reverts}")
    } else if !rollback_to.is_empty() {
        format!("up/rb/{machine_id}/{entry}/{rollback_to}")
    } else {
        format!("up/{machine_id}/{entry}/{version}")
    }
}

/// 核对本机中心 `entry` 记录的目标（版本/撤回/退回）是否仍与 `state.db` 这一行一致。
pub(super) fn local_target_matches(local: &Value, r: &Request) -> bool {
    if r.is_revert() {
        local["reverts"].as_str() == Some(r.reverts.as_str())
    } else if r.is_rollback() {
        local["to"].as_str() == Some(r.rollback_to.as_str())
    } else {
        local["change"].as_str() == Some(r.change.as_str())
            && local["version"].as_str() == Some(r.version.as_str())
            && local["reverts"].is_null()
            && local["to"].is_null()
    }
}

/// 核对本机中心这条请求是否仍是 `waiting` 且目标未变（S3）。
fn local_entry_waiting_matches(local: &Value, r: &Request) -> bool {
    local["ok"] == true
        && local["state"].as_str() == Some("waiting")
        && local_target_matches(local, r)
}

/// 把还没送上去的落地/撤回/退回请求送到服务器排队。本机同一改动多条待发时只发最新一版。
pub fn send_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    cancel::forward_cancels(m, link)?;
    let pending = pick_newest_landings(m, link)?;
    let mut count = 0;
    for r in pending {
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

/// 本机同一改动有多条待发落地请求（`new`/`sending`）时，只保留版本最新的一条发送，
/// 旧版收尾为 `canceling`（已在 `sending` 的补记进 `superseded` 并先取消）。
fn pick_newest_landings(m: &mut Machine, link: &mut dyn Link) -> Result<Vec<Request>> {
    let all = m.state.requests(&["new", "sending"])?;
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, r) in all.iter().enumerate() {
        if r.is_land() {
            groups.entry(r.change.clone()).or_default().push(idx);
        }
    }
    let mut skip = vec![false; all.len()];
    let mut need_cancel = false;
    for (change, idxs) in groups {
        if idxs.len() <= 1 {
            continue;
        }
        let commits = local_version_order(m, &change);
        let winner = *idxs
            .iter()
            .max_by_key(|&&i| {
                let r = &all[i];
                let pos = commits.iter().position(|c| c == &r.version);
                (pos, r.entry)
            })
            .expect("group non-empty");
        for i in idxs {
            if i == winner {
                continue;
            }
            skip[i] = true;
            let old = &all[i];
            if old.state == "sending" {
                m.state
                    .note_superseded(old.entry, &old.change, &old.version, "", "", None)?;
                need_cancel = true;
            }
            m.state.move_request(
                old.entry,
                &old.version,
                &old.state,
                "canceling",
                None,
                "本机有更新的版本等待落地",
            )?;
        }
    }
    if need_cancel {
        cancel::cancel_superseded(m, link)?;
    }
    Ok(all
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| (!skip[i]).then_some(r))
        .collect())
}

fn local_version_order(m: &Machine, change: &str) -> Vec<String> {
    let local = m.run.request(&json!({"op": "show", "id": change}));
    if local["ok"] != true {
        return vec![];
    }
    local["all_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["commit"].as_str().map(String::from))
        .collect()
}

/// 发往服务器前先把 `new` 切到 `sending` 并核对本机条目仍是 `waiting` 且目标一致（S3）。
/// 若被并发 `pre-land` 覆盖或本机条目已换版/取消，立刻中止不发。
fn prepare_send(m: &Machine, r: &Request, tried: bool) -> Result<Option<Value>> {
    if !tried
        && !m
            .state
            .move_request(r.entry, &r.version, "new", "sending", None, "")?
    {
        return Ok(None);
    }
    let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
    if !local_entry_waiting_matches(&asked, r) {
        if !tried {
            let _ = m
                .state
                .move_request(r.entry, &r.version, "sending", "new", None, "");
        }
        return Ok(None);
    }
    Ok(Some(asked))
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
    let tried = r.state == "sending";
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = request_id(&id, r.entry, &r.version, "", "");
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some((to, entry, landed)) =
        already_asked_landing(link, server_shown.as_ref(), &r.version, expected_rid)?
    {
        let moved = m
            .state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        if moved && landed {
            m.server_main = None;
        }
        return Ok(moved);
    }
    let Some(asked) = prepare_send(m, r, tried)? else {
        return Ok(false);
    };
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
    let commits = local_version_order(m, change);
    let srv_idx = commits.iter().position(|c| c == srv_latest);
    let req_idx = commits.iter().position(|c| c == version);
    Ok(matches!((srv_idx, req_idx), (Some(s), Some(q)) if s > q))
}

/// 转发单次撤回请求（带本机发起人 `who`）。
fn send_revert(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let tried = r.state == "sending";
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = request_id(&id, r.entry, "", &r.reverts, "");
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some((to, entry, landed)) = already_asked_revert(link, r, expected_rid)? {
        let moved = m
            .state
            .move_request(r.entry, &r.version, &r.state, to, entry, "")?;
        if moved && landed {
            m.server_main = None;
        }
        return Ok(moved);
    }
    let Some(asked) = prepare_send(m, r, tried)? else {
        return Ok(false);
    };
    let mut req = json!({
        "op": "revert",
        "landing": r.reverts,
        "message": asked["message"].as_str().unwrap_or(""),
        "request_id": req_id,
    });
    attach_who(&mut req, &r.who);
    finish_send(m, link, r, req, "撤回")
}

/// 转发退回主干请求（`revert --to`，带本机发起人 `who` 与本机记下的 `upto`）。
/// 不论是否送过都带着 `upto`，服务器主干不是它就报 `main_moved` 拒收（S6）。
fn send_rollback(m: &mut Machine, link: &mut dyn Link, r: &Request) -> Result<bool> {
    let tried = r.state == "sending";
    let id = m.machine_id()?.unwrap_or_default();
    let req_id = request_id(&id, r.entry, "", "", &r.rollback_to);
    let expected_rid = (!id.is_empty()).then_some(req_id.as_str());
    if let Some(rid) = expected_rid
        && let Some(se) = find_server_queue_entry_by_rid(link, rid)?
    {
        return m
            .state
            .move_request(r.entry, &r.version, &r.state, "sent", Some(se), "");
    }
    let Some(asked) = prepare_send(m, r, tried)? else {
        return Ok(false);
    };
    let Some(upto) = asked["upto"].as_str().filter(|s| !s.is_empty()) else {
        let why = "本机退回请求缺少 upto，为免误退不转发";
        m.state
            .move_request(r.entry, &r.version, "sending", "denied", None, why)?;
        return Ok(false);
    };
    let mut req = json!({
        "op": "revert",
        "to": r.rollback_to,
        "upto": upto,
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
            let moved = m
                .state
                .move_request(r.entry, &r.version, "sending", "sent", entry, "")?;
            if !moved {
                // S4：若并发 pre_land_cancel 刚把本行改成了 cancel_pending，把刚拿到的 server_entry 补写回去。
                let _ = m
                    .state
                    .set_server_entry_if_cancel_pending(r.entry, &r.version, entry);
            }
            Ok(moved)
        }
        Err((code, msg)) => {
            let why = if code == "main_moved" {
                format!(
                    "服务器主干已前进（{code}），不转发{label}：{msg}；请先同步再重新运行 aigit revert --to"
                )
            } else {
                format!("服务器不收这个{label}请求（{code}）：{msg}")
            };
            m.state
                .move_request(r.entry, &r.version, "sending", "denied", None, &why)?;
            Ok(false)
        }
    }
}

/// 核对落地请求是否已在服务器上落地或排队：只认 `landed`（未撤回）与精确 `request_id`，
/// 不再按“版本 + 是否送过”猜测（S1/S2/M8）；即使本行处于 `new`（如删库后被内核重问重建）
/// 也在 `shown["queue"]` 被他机压过时按精确 `request_id` 查队列，防止重复排队（S23 / upformal3 #16）。
/// 返回 `(state, server_entry, need_refresh_main)`。
fn already_asked_landing(
    link: &mut dyn Link,
    shown: Option<&Value>,
    version: &str,
    expected_request_id: Option<&str>,
) -> Result<Option<(&'static str, Option<i64>, bool)>> {
    let Some(shown) = shown else {
        return Ok(None);
    };
    let landed = shown["landed"].as_array().cloned().unwrap_or_default();
    if landed
        .iter()
        .any(|l| l["version"] == version && l["reverted"].is_null())
    {
        return Ok(Some(("settling", None, true)));
    }
    let Some(rid) = expected_request_id else {
        return Ok(None);
    };
    let last = &shown["queue"];
    if last["request_id"].as_str() == Some(rid) {
        let is_landed = last["state"].as_str() == Some("landed");
        return Ok(Some(("sent", last["entry"].as_i64(), is_landed)));
    }
    if !last.is_null()
        && let Some(se) = find_server_queue_entry_by_rid(link, rid)?
    {
        return Ok(Some(("sent", Some(se), false)));
    }
    Ok(None)
}

/// 核对撤回请求是否已在服务器上撤回或排队：只认 `landed.reverted` 与精确 `request_id`。
fn already_asked_revert(
    link: &mut dyn Link,
    r: &Request,
    expected_request_id: Option<&str>,
) -> Result<Option<(&'static str, Option<i64>, bool)>> {
    if !r.change.is_empty()
        && let Some(shown) = show_on_server(link, &r.change)?
    {
        let landed = shown["landed"].as_array().cloned().unwrap_or_default();
        if landed
            .iter()
            .any(|l| l["main"] == r.reverts.as_str() && !l["reverted"].is_null())
        {
            return Ok(Some(("settling", None, true)));
        }
    }
    let Some(rid) = expected_request_id else {
        return Ok(None);
    };
    Ok(find_server_queue_entry_by_rid(link, rid)?.map(|id| ("sent", Some(id), false)))
}

/// 按精确 `request_id` 在服务器队列里找属于本请求的记录号。
pub(super) fn find_server_queue_entry_by_rid(
    link: &mut dyn Link,
    expected_request_id: &str,
) -> Result<Option<i64>> {
    let said = link.call(json!({"op": "queue", "all": true}))?;
    let got = crate::machine::checked(said)?;
    let found = got["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|e| e["request_id"].as_str() == Some(expected_request_id))
        .and_then(|e| e["entry"].as_i64());
    Ok(found)
}

/// 服务器上的 `show`；服务器上还没有这个改动时是 `None`。
pub(super) fn show_on_server(link: &mut dyn Link, change: &str) -> Result<Option<Value>> {
    let said = link.call(json!({"op": "show", "id": change}))?;
    match answer(&said) {
        Ok(_) => Ok(Some(said)),
        Err((code, _)) if code == "not_found" => Ok(None),
        Err(_) => report_error(&said),
    }
}
