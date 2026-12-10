//! 往上送：本机 `main` 分支上的提交、本机改动最新的一版和关掉、落地和撤回请求。

mod requests;

pub use requests::{
    LocalAsk, LocalQueue, ReqKind, cancel_late_alarm_key, kind_from_request_id, parse_request_id,
    read_local_queue, reconcile_requests,
};
pub(crate) use requests::{RetireMode, RetireOutcome, RetireTarget, id, outcome, retire_request};

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::local::DivergenceKind;
use crate::machine::{Machine, Report};
use crate::mainline;
use crate::reaction::{self, Reaction};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// 拉回来的服务器主干放在这里。
pub const UPSTREAM_MAIN: &str = "refs/aigit/upstream/main";

/// `latest` 单项里的改动号。
pub(crate) fn item_id(item: &Value) -> Option<&str> {
    item["change"]["id"]
        .as_str()
        .or_else(|| item["id"].as_str())
}

/// 服务器 `latest` 单项是否属于本机。
pub(crate) fn is_mine(item: &Value, me: Option<&str>) -> bool {
    let Some(me) = me else { return false };
    let owner = item["dir"]["machine"]
        .as_str()
        .or(item["version"]["who"]["machine_id"].as_str());
    owner == Some(me)
}

/// 服务器的主干拉到 `UPSTREAM_MAIN`（和上次拉到的不一样时才拉）。
///
/// 本机只记一个引用 `UPSTREAM_MAIN`：先拉对象但不覆盖旧引用，若新服务器主干不包含旧引用
/// 且本机主干仍带着被退掉的提交，先落盘 `rewound` 警报，再推进 `UPSTREAM_MAIN`。
pub fn fetch_main(m: &Machine, link: &mut dyn Link) -> Result<Option<String>> {
    crate::compat::cleanup_legacy_seen_ref(m)?;
    let prev = m.run.rev(UPSTREAM_MAIN)?;
    if m.server_main.is_none() || prev != m.server_main {
        link.fetch(&[MAIN_REF.to_string()])?;
        let server = match m.server_main.as_deref() {
            Some(sha) if m.run.rev(sha)?.is_some() => sha.to_string(),
            _ => match m.run.rev("FETCH_HEAD")? {
                Some(sha) => sha,
                None => return Ok(None),
            },
        };
        if let Some(prev) = prev.as_deref()
            && prev != server
            && !m.run.is_ancestor(prev, &server)?
            && let Some(local) = m.run.rev(MAIN_REF)?
            && mainline::carries_from(&m.run, &local, prev, &server)?
        {
            mainline::alarm_rewound(&m.state, prev, &server, &local)?;
        }
        m.run.git_ok(&["update-ref", UPSTREAM_MAIN, &server])?;
        return Ok(Some(server));
    }
    Ok(prev)
}

/// 本机主干有服务器没有的提交（本机 `main` 分支上用 git 做的）：推上去并进服务器的主干。
pub fn main(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let info = m.local(json!({"op": "main"}))?;
    let Some(mut local) = info["main"].as_str().map(String::from) else {
        return Ok(());
    };
    let Some(server) = fetch_main(m, link)? else {
        return Ok(());
    };
    if !take_resolved_merge(m, &info, &mut local, &server)? {
        return Ok(());
    }
    if mainline::clear_divergence_if_ancestor(&m.run, &m.state, &local, &server)? {
        return Ok(());
    }
    // 已经记着服务器主干退回（且本机主干还未对齐到服务器主干）：不送回去，等人 reset。
    if m.state.divergence()? == Some(DivergenceKind::Rewound) {
        return Ok(());
    }
    let id = m.machine_id()?.unwrap_or_else(|| "unknown".into());
    link.push(&[format!("+{local}:refs/aigit/upstream/in/{id}")])?;
    // 带着看到的服务器主干：中间被退回过，服务器不收（`advance` 的 `base`）。
    let said =
        link.call(json!({"op": "main_in", "commit": local, "machine": id, "base": server}))?;
    apply_main_in_reply(m, link, &local, said)
}

/// 本机 `main` 分支停在解决冲突后的合并提交上（带着服务器主干的真落地）时，
/// 核对本机已配 `aigit.landingsFrom = refs/aigit/upstream/main` 后请本机内核前进
/// （由该配置担保服务器主干能到的落地提交；若本机另有手写假说明行，内核拒收并记入
/// `main_conflict`）。返回 `false` 表示已停止本轮（记了分叉或遇瞬时错）。
fn take_resolved_merge(
    m: &Machine,
    info: &Value,
    local: &mut String,
    server: &str,
) -> Result<bool> {
    let Some(branch) = info["mirror"]["at"].as_str() else {
        return Ok(true);
    };
    if branch == local.as_str()
        || !m.run.is_ancestor(local, branch)?
        || !mainline::carries_from(&m.run, branch, server, local)?
    {
        return Ok(true);
    }
    let configured = m.git.config(crate::install::LANDINGS_FROM_KEY)?;
    if configured.as_deref().map(str::trim) != Some(UPSTREAM_MAIN) {
        return crate::err(
            "config",
            format!(
                "本机未将 {} 设为 {UPSTREAM_MAIN}，无法认服务器主干上的落地：请运行 aigit upstream install",
                crate::install::LANDINGS_FROM_KEY
            ),
        );
    }
    let said = m.local_raw(&json!({
        "op": "advance",
        "commit": branch,
        "base": local,
    }));
    if said["ok"] != true {
        return mainline::handle_local_advance_error(m, &said, "本机主干接不住分支上的提交");
    }
    if let Some(new_local) = said["main"].as_str() {
        *local = new_local.to_string();
    }
    Ok(true)
}

fn apply_main_in_reply(
    m: &mut Machine,
    link: &mut dyn Link,
    local: &str,
    said: Value,
) -> Result<()> {
    match answer(&said) {
        Ok(v) => {
            let mut server_after = None;
            if let Some(new_main) = v["main"].as_str().map(String::from) {
                m.server_main = Some(new_main.clone());
                // `main_in` 成功后立刻落盘 `UPSTREAM_MAIN`，
                // 避免后续步骤失败未跑到 `follow_main`、期间服务器退回导致重推。
                if m.run.rev(&new_main)?.is_some() {
                    m.run.git_ok(&["update-ref", UPSTREAM_MAIN, &new_main])?;
                } else {
                    fetch_main(m, link)?;
                }
                server_after = Some(new_main);
            }
            let target = server_after.as_deref().unwrap_or(local);
            mainline::clear_divergence_if_ancestor(&m.run, &m.state, local, target)?;
        }
        Err((code, msg)) => match reaction::classify(&code) {
            Reaction::Transient => {}
            Reaction::Divergence(DivergenceKind::Rewound) => {
                m.state
                    .set_divergence(DivergenceKind::Rewound, &msg, aigit_plugin_kit::now())?;
            }
            Reaction::Divergence(DivergenceKind::MainConflict) => {
                let paths: Vec<&str> = said["data"]["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .collect();
                let text = if paths.is_empty() {
                    format!("本机主干送不上去（{code}）：{msg}")
                } else {
                    format!("本机主干送不上去（{code}）：{msg}（{}）", paths.join("、"))
                };
                m.state.set_divergence(
                    DivergenceKind::MainConflict,
                    &text,
                    aigit_plugin_kit::now(),
                )?;
            }
            Reaction::Offline | Reaction::SameNameAlarm | Reaction::SyncAlarm => {
                crate::machine::checked(said)?;
            }
        },
    }
    Ok(())
}

/// 找出本机还在等送上去的落地请求里，早于 `latest` 且晚于 `was` 的中间版本（按本机 `seq` 升序）。
fn pending_intermediate_versions(
    m: &Machine,
    change: &str,
    latest: &str,
    was: &str,
    local_waiting: &[LocalAsk],
) -> Result<Vec<String>> {
    let wanted: Vec<&str> = local_waiting
        .iter()
        .filter(|r| {
            r.kind == ReqKind::Land && r.change == change && r.version != latest && r.version != was
        })
        .map(|r| r.version.as_str())
        .collect();
    if wanted.is_empty() {
        return Ok(vec![]);
    }
    let all = m.local(json!({"op": "show", "id": change}))?;
    let commits: Vec<&str> = all["all_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["commit"].as_str())
        .collect();
    let after = if was.is_empty() {
        None
    } else {
        commits.iter().position(|c| *c == was)
    };
    let mut out = vec![];
    for (idx, c) in commits.iter().enumerate() {
        if after.is_some_and(|w| idx <= w) || *c == latest {
            continue;
        }
        if wanted.contains(c) && !out.iter().any(|x| x == c) {
            out.push((*c).to_string());
        }
    }
    Ok(out)
}

fn version_ref(change: &str, version: &str) -> String {
    format!("{version}:refs/aigit/v/{change}/{version}")
}

/// 往服务器发一个版本；不另存 `sent` 表，`previous` 直接取自服务器当前最新一版。
/// 返回 `Ok((sent_one, server_closed))`。
fn publish_one(
    link: &mut dyn Link,
    change: &str,
    version: &str,
    dir: &Value,
    prev: &mut Option<String>,
    pushed: bool,
) -> Result<(bool, bool)> {
    if !pushed {
        link.push(&[version_ref(change, version)])?;
    }
    let prev_tag = prev.as_deref().unwrap_or("");
    let mut req = json!({
        "op": "publish",
        "change": change,
        "commit": version,
        "dir": dir,
        "request_id": format!("up/pub/{version}/{prev_tag}"),
    });
    if let Some(was) = prev.as_deref() {
        req["previous"] = json!(was);
    }
    let said = link.call(req)?;
    match answer(&said) {
        Ok(v) => {
            *prev = Some(version.to_string());
            let server_open = v["change"]["state"].as_str().unwrap_or("open") == "open";
            Ok((v["added"] != false, !server_open))
        }
        Err((code, _)) if code == "closed" => Ok((false, true)),
        Err(_) => report_error(&said),
    }
}

/// 批量查询不在服务器开放列表里的本机自有改动，区分新改动与服务器已关闭改动。
fn fetch_missing_on_server(
    link: &mut dyn Link,
    local_own: &[(&str, &Value)],
    srv_open_map: &HashMap<&str, &Value>,
) -> Result<HashMap<String, Value>> {
    let missing_ids: Vec<String> = local_own
        .iter()
        .filter(|(id, _)| !srv_open_map.contains_key(*id))
        .map(|(id, _)| (*id).to_string())
        .collect();
    let mut missing_map = HashMap::new();
    for chunk in missing_ids.chunks(batch::MAX) {
        for (id, item) in chunk.iter().zip(batch::server(link, chunk)?) {
            if item["ok"] != true && item["error"] != "not_found" {
                crate::machine::checked(item)?;
            } else {
                missing_map.insert(id.clone(), item);
            }
        }
    }
    Ok(missing_map)
}

/// 清理已不在本机开放自有改动里的遗留 `send:*` 和 `server_closed:*` 警报。
fn clear_stale_send_alarms(m: &Machine, local_own: &[(&str, &Value)]) -> Result<()> {
    let open_set: HashSet<&str> = local_own.iter().map(|(id, _)| *id).collect();
    for (kind, _, _) in m.state.alarms()? {
        if let Some(cid) = kind
            .strip_prefix("send:")
            .or_else(|| kind.strip_prefix("server_closed:"))
            && !open_set.contains(cid)
        {
            m.state.clear_alarm(&kind)?;
        }
    }
    Ok(())
}

struct SendPlan<'a> {
    change: &'a str,
    local_item: &'a Value,
    versions: Vec<String>,
    prev: Option<String>,
}

/// 为单个本机自有改动规划待送版本（先补送排队中的中间版本，再送最新一版），并收集推包 refspec。
fn plan_change_versions<'a>(
    m: &Machine,
    change: &'a str,
    local_item: &'a Value,
    srv_ver: Option<&str>,
    local_waiting: &[LocalAsk],
    refspecs: &mut Vec<String>,
) -> Result<Option<SendPlan<'a>>> {
    let Some(local_ver) = local_item["version"]["commit"].as_str() else {
        return Ok(None);
    };
    let was = srv_ver.unwrap_or("");
    let mut versions = pending_intermediate_versions(m, change, local_ver, was, local_waiting)?;
    if local_ver != was {
        versions.push(local_ver.to_string());
    }
    if versions.is_empty() {
        return Ok(None);
    }
    for v in &versions {
        refspecs.push(version_ref(change, v));
    }
    Ok(Some(SendPlan {
        change,
        local_item,
        versions,
        prev: srv_ver.map(str::to_string),
    }))
}

/// 批量推送并逐个 `publish` 待发版本（`sync_versions` 与 `push_change_for_request` 共用）：
/// - `Offline` 中断整轮；
/// - `Transient`（`busy`、`stale_session` 等）不记 `send:<改动>`，留待下轮重试；
/// - 其余要人处理的错记 `send:<改动>` 不挡其它改动；服务器已关记 `server_closed:<改动>`。
///
/// 返回是否遇到瞬时错误（供 `build_land_request` 决定下轮重试而不是永久拒绝请求）。
fn publish_plans(
    m: &Machine,
    link: &mut dyn Link,
    refspecs: &[String],
    plans: Vec<SendPlan<'_>>,
    report: &mut Report,
) -> Result<bool> {
    if !refspecs.is_empty() {
        link.push(refspecs)?;
    }
    let mut had_transient = false;
    for SendPlan {
        change: cid,
        local_item,
        versions,
        mut prev,
    } in plans
    {
        let dir = &local_item["dir"];
        let mut ok = true;
        for v in versions {
            match publish_one(link, cid, &v, dir, &mut prev, true) {
                Ok((added, server_closed)) => {
                    if added {
                        report.sent_versions += 1;
                    }
                    if server_closed {
                        crate::down::note_server_closed_alarm(m, cid, None)?;
                        break;
                    }
                    m.state.clear_alarm(&format!("server_closed:{cid}"))?;
                }
                Err(e) => match reaction::classify(&e.code) {
                    Reaction::Offline => return Err(e),
                    Reaction::Transient => {
                        ok = false;
                        had_transient = true;
                        break;
                    }
                    Reaction::Divergence(_) | Reaction::SameNameAlarm | Reaction::SyncAlarm => {
                        ok = false;
                        let text = format!("改动 {cid} 送不上去：{}", e.message);
                        m.state
                            .alarm(&format!("send:{cid}"), &text, aigit_plugin_kit::now())?;
                        break;
                    }
                },
            }
        }
        if ok {
            m.state.clear_alarm(&format!("send:{cid}"))?;
        }
    }
    Ok(had_transient)
}

/// 比对本机开着的自有改动与服务器现状：服务器缺的版本一次推上去并 `publish`。
/// 返回服务器上已关且本机无未送新版的改动 `(change, close_reason)`，待请求收尾后跟关。
pub fn sync_versions(
    m: &mut Machine,
    link: &mut dyn Link,
    local_open: &[Value],
    server_open: &[Value],
    local_waiting: &[LocalAsk],
    report: &mut Report,
) -> Result<Vec<(String, String)>> {
    let srv_open_map: HashMap<&str, &Value> = server_open
        .iter()
        .filter_map(|item| item_id(item).map(|id| (id, item)))
        .collect();
    let local_own: Vec<(&str, &Value)> = local_open
        .iter()
        .filter(|item| item["ok"] == true && item["dir"]["gone"].is_boolean())
        .filter_map(|item| item_id(item).map(|id| (id, item)))
        .collect();
    let missing_map = fetch_missing_on_server(link, &local_own, &srv_open_map)?;

    let mut follow_closes = vec![];
    let mut plans = vec![];
    let mut refspecs = vec![];
    for &(cid, local_item) in &local_own {
        let Some(local_ver) = local_item["version"]["commit"].as_str() else {
            continue;
        };
        let srv_item = srv_open_map
            .get(cid)
            .copied()
            .or_else(|| missing_map.get(cid));
        if let Some(srv) = srv_item
            && srv["ok"] == true
            && srv["change"]["state"].as_str().unwrap_or("open") != "open"
        {
            let srv_ver = srv["version"]["commit"].as_str().unwrap_or("");
            let reason = srv["change"]["close_reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("closed");
            m.state.clear_alarm(&format!("send:{cid}"))?;
            if local_ver == srv_ver {
                follow_closes.push((cid.to_string(), reason.to_string()));
            } else {
                crate::down::note_server_closed_alarm(m, cid, Some(reason))?;
            }
            continue;
        }
        let srv_ver = srv_item
            .filter(|s| s["ok"] == true)
            .and_then(|s| s["version"]["commit"].as_str());
        if srv_ver == Some(local_ver) {
            m.state.clear_alarm(&format!("send:{cid}"))?;
            m.state.clear_alarm(&format!("server_closed:{cid}"))?;
            continue;
        }
        if let Some(plan) =
            plan_change_versions(m, cid, local_item, srv_ver, local_waiting, &mut refspecs)?
        {
            plans.push(plan);
        }
    }

    publish_plans(m, link, &refspecs, plans, report)?;
    clear_stale_send_alarms(m, &local_own)?;
    Ok(follow_closes)
}

/// 供 `reconcile` 在本机落地请求的某一版尚不在服务器上时临时补发一次。
/// 与 `sync_versions` 共用同一条“规划版本 → push → 逐版 publish”路径（含更新
/// `report.sent_versions` 与维护 `send:<改动>` / `server_closed:<改动>` 警报）。
/// 返回 `Ok(true)` 表示遇到瞬时错误，调用方应留待下轮重试而非永久拒绝请求。
pub(super) fn push_change_for_request(
    m: &Machine,
    link: &mut dyn Link,
    change: &str,
    server_shown: Option<&Value>,
    local_waiting: &[LocalAsk],
    report: &mut Report,
) -> Result<bool> {
    let shown = batch::local(m, &[change.to_string()])?;
    let local_item = &shown[0];
    if local_item["ok"] != true || !local_item["dir"]["gone"].is_boolean() {
        return Ok(false);
    }
    let srv_ver = server_shown.and_then(|s| s["version"]["commit"].as_str());
    let mut refspecs = vec![];
    let Some(plan) =
        plan_change_versions(m, change, local_item, srv_ver, local_waiting, &mut refspecs)?
    else {
        return Ok(false);
    };
    publish_plans(m, link, &refspecs, vec![plan], report)
}

/// 双向同步关闭（放在排队请求对账之后）：
/// 1. 服务器已关且本机无未送新版的自有改动，在本机带 `unless_queued: true` 跟着关；
/// 2. 本机已关但服务器还开着的自有改动，在服务器带 `unless_queued: true` 关掉。
pub fn sync_closes(
    m: &Machine,
    link: &mut dyn Link,
    local_open: &[Value],
    server_open: &[Value],
    follow_closes: &[(String, String)],
    report: &mut Report,
) -> Result<()> {
    for (cid, reason) in follow_closes {
        let closed = m.local(json!({
            "op": "close",
            "change": cid,
            "reason": reason,
            "unless_queued": true,
        }))?;
        if closed["change"]["state"].as_str() != Some("open") {
            m.state.clear_alarm(&format!("server_closed:{cid}"))?;
        }
    }

    let me = m.machine_id()?;
    let local_open_ids: HashSet<&str> = local_open.iter().filter_map(item_id).collect();
    let srv_own_extra: Vec<(&str, &Value)> = server_open
        .iter()
        .filter(|item| is_mine(item, me.as_deref()))
        .filter_map(|item| item_id(item).map(|id| (id, item)))
        .filter(|(id, _)| !local_open_ids.contains(id))
        .collect();
    if srv_own_extra.is_empty() {
        return Ok(());
    }
    let extra_ids: Vec<String> = srv_own_extra.iter().map(|(id, _)| (*id).into()).collect();
    let mut srv_by_id: HashMap<&str, &Value> = srv_own_extra.into_iter().collect();
    for chunk in extra_ids.chunks(batch::MAX) {
        let local_items = batch::local(m, chunk)?;
        for (cid, local_item) in chunk.iter().zip(&local_items) {
            if local_item["ok"] != true
                || !local_item["dir"]["gone"].is_boolean()
                || local_item["change"]["state"].as_str() == Some("open")
            {
                continue;
            }
            if let Some(srv_item) = srv_by_id.remove(cid.as_str()) {
                let srv_ver = srv_item["version"]["commit"].as_str();
                if let Some(local_ver) = local_item["version"]["commit"].as_str()
                    && Some(local_ver) != srv_ver
                {
                    let mut prev = srv_ver.map(str::to_string);
                    let _ = publish_one(link, cid, local_ver, &local_item["dir"], &mut prev, false);
                }
            }
            let reason = local_item["change"]["close_reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("closed");
            let said = link.call(json!({
                "op": "close",
                "change": cid,
                "reason": reason,
                "unless_queued": true,
            }))?;
            match answer(&said) {
                Ok(v) if v["change"]["state"].as_str() != Some("open") => {
                    report.closed += 1;
                }
                Ok(_) => {}
                Err((code, _)) if code == "not_found" => {}
                Err(_) => return report_error(&said),
            }
        }
    }
    Ok(())
}

pub(crate) fn report_error<T>(said: &Value) -> Result<T> {
    crate::machine::checked(said.clone()).map(|_| unreachable!("checked an error"))
}
