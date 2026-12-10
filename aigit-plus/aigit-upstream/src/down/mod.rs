//! 往下拿：服务器的主干、别的机器的改动、给本机目录的信。

mod mail;

pub use mail::mail;

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::local::DivergenceKind;
use crate::machine::Machine;
use crate::mainline;
use crate::up::{fetch_main, is_mine, item_id};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};
use std::collections::HashMap;

/// 本机主干跟上服务器的：只往前移（服务器主干包含本机主干时）。移了是 `true`。
pub fn follow_main(m: &mut Machine, link: &mut dyn Link) -> Result<bool> {
    let Some(server) = fetch_main(m, link)? else {
        return Ok(false);
    };
    let Some(local) = m.run.rev(MAIN_REF)? else {
        return Ok(false);
    };
    if local == server {
        mainline::clear_divergence_if_ancestor(&m.run, &m.state, &local, &server)?;
        return Ok(false);
    }
    if m.run.is_ancestor(&server, &local)? {
        // 本机主干领先服务器（含 rewound 或尚未送上的提交）：不是服务器主干的祖先，不能清分叉警报。
        return Ok(false);
    }
    if !m.run.is_ancestor(&local, &server)? {
        if m.state.divergence()?.is_none() {
            let text = format!(
                "本机主干 {} 和服务器的主干 {} 分开了，本机主干先不动",
                aigit_plugin_kit::short_id(&local),
                aigit_plugin_kit::short_id(&server)
            );
            m.state
                .set_divergence(DivergenceKind::MainConflict, &text, aigit_plugin_kit::now())?;
        }
        return Ok(false);
    }
    // 内核的 `advance`：带着读到的本机主干（这中间被退回过就不移），`landings: true` 把
    // 服务器的主干原样接过来，服务器的落地照认（只认本机中心里有的版本，后到的版本记进来
    // 时补认），排着的请求记成已落地。
    let said = m.local_raw(&json!({
        "op": "advance", "commit": server, "base": local, "landings": true,
    }));
    if said["ok"] != true {
        return mainline::handle_local_advance_error(m, &said, "本机主干跟不上服务器主干");
    }
    let now_local = said["main"].as_str().unwrap_or(&server);
    mainline::clear_divergence_if_ancestor(&m.run, &m.state, now_local, &server)?;
    Ok(said["advanced"] == true)
}

/// 拉下来的版本先放在这里，本机中心 `publish` 之后删掉。
fn taken_ref(change: &str) -> String {
    format!("refs/aigit/upstream/v/{change}")
}

/// 核对本机仍开着、但不在服务器开放列表里的远端改动：已关闭的补关，并发重开的留待导入。
fn close_stale_remote(
    m: &Machine,
    link: &mut dyn Link,
    me: Option<&str>,
    local_open: &[Value],
    server_open: &[Value],
) -> Result<Vec<(String, Value)>> {
    let srv_open_all: HashMap<&str, &Value> = server_open
        .iter()
        .filter(|item| item["ok"] == true)
        .filter_map(|item| item_id(item).map(|id| (id, item)))
        .collect();
    let stale_remote: Vec<String> = local_open
        .iter()
        .filter(|item| item["ok"] == true && item["dir"]["gone"].is_null())
        .filter_map(item_id)
        .filter(|id| !srv_open_all.contains_key(*id))
        .map(str::to_string)
        .collect();
    let mut reopened_extra = vec![];
    for chunk in stale_remote.chunks(batch::MAX) {
        for (cid, shown) in chunk.iter().zip(batch::server(link, chunk)?) {
            match answer(&shown) {
                Ok(_) if shown["change"]["state"].as_str().unwrap_or("open") == "open" => {
                    if !is_mine(&shown, me) {
                        reopened_extra.push((cid.clone(), shown));
                    }
                }
                Ok(_) => {
                    let reason = shown["change"]["close_reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("closed");
                    m.local(json!({
                        "op": "close",
                        "change": cid,
                        "reason": reason,
                        "unless_queued": true,
                    }))?;
                }
                Err((code, _)) if code == "not_found" => {
                    m.local(json!({
                        "op": "close",
                        "change": cid,
                        "reason": "closed",
                        "unless_queued": true,
                    }))?;
                }
                Err(_) => return crate::machine::checked(shown).map(|_| vec![]),
            }
        }
    }
    Ok(reopened_extra)
}

/// 比对服务器开着的远端改动与本机中心：
/// 1. 服务器已关、本机仍开着的远端改动，在本机带 `unless_queued: true` 补关；
/// 2. 服务器上别的机器开着的改动，按提交号（不按事件序号）比对，本机缺的批量拉取导入。
pub fn sync_remote(
    m: &mut Machine,
    link: &mut dyn Link,
    local_open: &[Value],
    server_open: &[Value],
) -> Result<usize> {
    let me = m.machine_id()?;
    let local_map: HashMap<&str, &Value> = local_open
        .iter()
        .filter(|item| item["ok"] == true)
        .filter_map(|item| item_id(item).map(|id| (id, item)))
        .collect();
    let reopened_extra = close_stale_remote(m, link, me.as_deref(), local_open, server_open)?;

    let candidates: Vec<(String, Value)> = server_open
        .iter()
        .filter(|item| item["ok"] == true && !is_mine(item, me.as_deref()))
        .filter_map(|item| item_id(item).map(|id| (id.to_string(), item.clone())))
        .chain(reopened_extra)
        .collect();
    import_missing_versions(m, link, &local_map, &candidates)
}

fn import_missing_versions(
    m: &Machine,
    link: &mut dyn Link,
    local_map: &HashMap<&str, &Value>,
    candidates: &[(String, Value)],
) -> Result<usize> {
    let mut to_import = vec![];
    let mut refspecs = vec![];
    let mut fetched_changes = vec![];
    for (cid, shown) in candidates {
        let Some(srv_ver) = shown["version"]["commit"].as_str() else {
            continue;
        };
        let local_ver = local_map
            .get(cid.as_str())
            .and_then(|item| item["version"]["commit"].as_str());
        if local_ver == Some(srv_ver) {
            continue;
        }
        if m.run.rev(srv_ver)?.is_none() {
            refspecs.push(format!("+refs/aigit/v/{cid}/{srv_ver}:{}", taken_ref(cid)));
            fetched_changes.push(cid.as_str());
        }
        to_import.push((cid.as_str(), srv_ver, shown));
    }
    if !refspecs.is_empty() {
        link.fetch(&refspecs)?;
    }

    let mut count = 0;
    for (cid, srv_ver, shown) in to_import {
        let mut req = json!({
            "op": "publish",
            "change": cid,
            "commit": srv_ver,
            "request_id": format!("down/{srv_ver}"),
        });
        if !shown["dir"].is_null() {
            req["dir"] = shown["dir"].clone();
        }
        let said = m.local_raw(&req);
        match said["error"].as_str() {
            _ if said["ok"] == true => {
                if said["added"] != false {
                    count += 1;
                }
            }
            // 本机处在 apart/rewound 尚未跟上主干撤回（closed）或基线尚不在本机主干上（invalid）：留待下轮补导。
            Some("closed" | "invalid") => {}
            _ => crate::machine::checked(said).map(|_| ())?,
        }
    }
    for cid in fetched_changes {
        let _ = m.run.git(&["update-ref", "-d", &taken_ref(cid)]);
    }
    Ok(count)
}
/// 本机有未送出的新版本、但服务器已关掉该改动时记的警报（不静默关改动，不打断干活）。
pub(crate) fn note_server_closed_alarm(
    m: &Machine,
    change: &str,
    reason: Option<&str>,
) -> Result<()> {
    let short = aigit_plugin_kit::short_id(change);
    let why = match reason.filter(|r| !r.is_empty()) {
        Some(r) => format!("（原因：{r}）"),
        None => String::new(),
    };
    let text = format!(
        "改动 {short} 已在服务器上关闭{why}，但本机还有未送出的新版本：本机先不自动关，确认不再需要后可在本机运行 aigit close {short}"
    );
    m.state.alarm(
        &format!("server_closed:{change}"),
        &text,
        aigit_plugin_kit::now(),
    )
}
