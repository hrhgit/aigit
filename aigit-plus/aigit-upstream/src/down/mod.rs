//! 往下拿：服务器的主干、别的机器的改动、给本机目录的信。

mod mail;

pub use mail::mail;

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::machine::{Machine, SERVER_SEQ};
use crate::up::{UPSTREAM_MAIN, fetch_main};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};

/// 本机主干跟上服务器的：只往前移（服务器主干包含本机主干时）。移了是 `true`。
pub fn follow_main(m: &mut Machine, link: &mut dyn Link) -> Result<bool> {
    let Some(server) = fetch_main(m, link)? else {
        return Ok(false);
    };
    let Some(local) = m.run.rev(MAIN_REF)? else {
        return Ok(false);
    };
    if local == server || m.run.is_ancestor(&server, &local)? {
        m.state.clear_alarm("apart")?;
        return Ok(false);
    }
    if !m.run.is_ancestor(&local, &server)? {
        let text = format!(
            "本机主干 {} 和服务器的主干 {} 分开了，本机主干先不动",
            aigit_plugin_kit::short_id(&local),
            aigit_plugin_kit::short_id(&server)
        );
        m.state.alarm("apart", &text, aigit_plugin_kit::now())?;
        return Ok(false);
    }
    // 内核的 `advance`：带着读到的本机主干（这中间被退回过就不移），`landings: true` 把
    // 服务器的主干原样接过来，服务器的落地照认（只认本机中心里有的版本，后到的版本记进来
    // 时补认），排着的请求记成已落地。
    let said = m.run.request(&json!({
        "op": "advance", "commit": server, "base": local, "landings": true,
    }));
    if said["ok"] != true {
        return Ok(false); // 主干在动、被退回：这次不移，下次再看
    }
    m.state.clear_alarm("apart")?;
    // main 分支跟上。
    m.local(json!({"op": "main"}))?;
    Ok(said["advanced"] == true)
}

/// 新机器首次同步（或 `state.db` 丢失重建、换服务器后）：
/// 1. 按服务器此刻仍开着的改动（`{"op":"changes","all":false}`）记进 `down_dirty`，跳过历史已关闭改动；
/// 2. 同时核对本机中心里仍开着的远端改动（`dir.gone == null`）：服务器上已经不开放的补关，
///    防止 `state.db` 丢失或换服务器后残留永久假冲突（M7/S8）；
/// 3. 最后把 `SERVER_SEQ` 置到 `last_event`，之后的 `down::scan` 补齐新事件。
pub fn bootstrap_open(m: &mut Machine, link: &mut dyn Link, last_event: i64) -> Result<()> {
    let me = m.machine_id()?;
    let mut server_open = std::collections::HashSet::new();
    let mut dirty = vec![];
    if last_event > 0 {
        let said = link.call(json!({"op": "changes", "all": false}))?;
        let got = crate::machine::checked(said)?;
        for c in got["changes"].as_array().into_iter().flatten() {
            let Some(id) = c["id"].as_str() else {
                continue;
            };
            let by = c["who"]["machine_id"].as_str();
            if me.is_some() && by == me.as_deref() {
                continue;
            }
            server_open.insert(id.to_string());
            dirty.push(id.to_string());
        }
    }
    close_stale_local_remote_changes(m, link, &server_open, &mut dirty)?;
    m.state
        .note_dirty("down_dirty", &dirty, SERVER_SEQ, last_event.max(0))
}

/// 找出本机中心里仍开着、但不在服务器开放列表里的远端改动（`dir.gone == null`）：
/// 向服务器批量核对——已关闭或服务器上不存在的就补关，若恰好并发重开则补进 `dirty`。
fn close_stale_local_remote_changes(
    m: &Machine,
    link: &mut dyn Link,
    server_open: &std::collections::HashSet<String>,
    dirty: &mut Vec<String>,
) -> Result<()> {
    let local_open = m.local(json!({"op": "changes", "all": false}))?;
    let candidates: Vec<String> = local_open["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .filter(|id| !server_open.contains(id))
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut stale_remote = vec![];
    for chunk in candidates.chunks(batch::MAX) {
        let shown = batch::local(m, chunk)?;
        for (id, item) in chunk.iter().zip(&shown) {
            if item["ok"] == true && item["dir"]["gone"].is_null() {
                stale_remote.push(id.clone());
            }
        }
    }
    for chunk in stale_remote.chunks(batch::MAX) {
        for (id, shown) in chunk.iter().zip(batch::server(link, chunk)?) {
            match answer(&shown) {
                Ok(_) => {
                    let state = shown["change"]["state"].as_str().unwrap_or("open");
                    if state == "open" {
                        dirty.push(id.clone());
                    } else {
                        let reason = shown["change"]["close_reason"].as_str().unwrap_or("closed");
                        m.local(json!({"op": "close", "change": id, "reason": reason}))?;
                    }
                }
                Err((code, _)) if code == "not_found" => {
                    m.local(json!({"op": "close", "change": id, "reason": "closed"}))?;
                }
                Err(_) => return crate::machine::checked(shown).map(|_| ()),
            }
        }
    }
    Ok(())
}

/// `down::scan` 只用 `version`、`closed`、`reverted`（`opened` 与首版 `version` 同事务发出），
/// 其余高频事件由内核在 SQL 里排除，减少同步下行载荷。
const DOWN_EXCLUDE: [&str; 13] = [
    "opened",
    "conflict_found",
    "conflict_cleared",
    "main_advanced",
    "landed",
    "landings_dropped",
    "enqueued",
    "candidate",
    "waiting",
    "rejected",
    "canceled",
    "noop",
    "queue_alarm",
];

/// 读服务器的事件：别的机器的改动有了新版本、关了或被撤回重开，记下来等着拿。
pub fn scan(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let me = m.machine_id()?;
    for _ in 0..100 {
        let since = m.state.seq(SERVER_SEQ)?;
        let said = link.call(json!({
            "op": "events",
            "since": since,
            "limit": 1000,
            "exclude": DOWN_EXCLUDE,
        }))?;
        let got = crate::machine::checked(said)?;
        let events = got["events"].as_array().cloned().unwrap_or_default();
        let next = got["next"].as_i64().unwrap_or(since);
        let mut dirty = vec![];
        let mut reopened = vec![];
        for e in &events {
            let Some(change) = e["change"].as_str() else {
                continue;
            };
            let kind = e["kind"].as_str().unwrap_or("");
            if !matches!(kind, "version" | "closed" | "opened" | "reverted") {
                continue;
            }
            let by = e["data"]["who"]["machine_id"].as_str();
            if me.is_some() && by == me.as_deref() {
                // 服务器上直接关掉了本机自己的改动：本机还没记成已关时放进 down_dirty，
                // 让 `import` 按本机是否有未送新版本与在途请求决定跟着关还是报警。
                if kind == "closed" && !m.state.sent(change)?.is_some_and(|(_, closed)| closed) {
                    dirty.push(change.to_string());
                }
                continue;
            }
            if kind == "reverted" {
                let seq = e["seq"].as_i64().unwrap_or(next);
                reopened.push((change.to_string(), seq));
            } else {
                dirty.push(change.to_string());
            }
        }
        m.state
            .note_dirty_reopened("down_dirty", &dirty, &reopened, SERVER_SEQ, next)?;
        if events.len() < 1000 {
            break;
        }
    }
    Ok(())
}

/// 拿进别的机器的改动：最新的一版在本机中心 `publish`，关了的也关掉。一批
/// 改动的最新一版只问服务器一次（`latest`），要拿的版本一次拉下来。
pub fn import(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    let mut count = 0;
    let me = m.machine_id()?;
    let dirty = m.state.dirty("down_dirty")?;
    for chunk in dirty.chunks(batch::MAX) {
        let mut todo = vec![];
        for (change, shown) in chunk.iter().zip(batch::server(link, chunk)?) {
            match answer(&shown) {
                Ok(_) => {}
                Err((code, _)) if code == "not_found" => {
                    m.state.clean("down_dirty", change)?;
                    continue;
                }
                Err(_) => return crate::machine::checked(shown).map(|_| count),
            }
            let theirs = shown["dir"]["machine"]
                .as_str()
                .or(shown["version"]["who"]["machine_id"].as_str());
            if me.is_some() && theirs == me.as_deref() {
                sync_own_closed(m, change, &shown)?;
                continue;
            }
            todo.push((change, shown));
        }
        let mut refspecs = vec![];
        for (change, shown) in &todo {
            if let Some(v) = to_take(m, change, shown)? {
                refspecs.push(format!("+refs/aigit/v/{change}/{v}:{}", taken_ref(change)));
            }
        }
        if !refspecs.is_empty() {
            link.fetch(&refspecs)?;
        }
        for (change, shown) in &todo {
            if import_one(m, change, shown)? {
                count += 1;
            }
        }
    }
    Ok(count)
}

/// 拉下来的版本先放在这里，本机中心 `publish` 之后删掉。
fn taken_ref(change: &str) -> String {
    format!("refs/aigit/upstream/v/{change}")
}

/// 要拿的那一版：比上次拿到的新时；从未拿进过且服务器上已经关闭的历史改动直接跳过。
fn to_take(m: &Machine, change: &str, shown: &Value) -> Result<Option<String>> {
    let had = m.state.imported(change)?;
    let state = shown["change"]["state"].as_str().unwrap_or("open");
    if had.is_none() && state != "open" {
        return Ok(None);
    }
    let (had_version, had_seq, _) = had.unwrap_or_default();
    let seq = shown["version"]["seq"].as_i64().unwrap_or(0);
    Ok(shown["version"]["commit"]
        .as_str()
        .filter(|v| *v != had_version && seq > had_seq)
        .map(str::to_string))
}

/// 拿进一个改动（要拿的那一版已经拉下来了）。拿进来了新版本是 `true`；本机
/// 主干还没到它的基线时留着下次再拿。
fn import_one(m: &mut Machine, change: &str, shown: &Value) -> Result<bool> {
    let had = m.state.imported(change)?;
    let had_closed = had.as_ref().is_some_and(|h| h.2);
    let mut added = false;
    let seq = shown["version"]["seq"].as_i64().unwrap_or(0);
    let state = shown["change"]["state"].as_str().unwrap_or("open");
    let mut done = true;
    if let Some(v) = to_take(m, change, shown)? {
        let (v, tmp) = (v.as_str(), taken_ref(change));
        let mut req = json!({"op": "publish", "change": change, "commit": v,
            "request_id": format!("down/{v}")});
        if !shown["dir"].is_null() {
            req["dir"] = shown["dir"].clone();
        }
        let said = m.run.request(&req);
        match said["error"].as_str() {
            _ if said["ok"] == true => {
                m.state.set_imported(change, v, seq, false)?;
                added = true;
            }
            // 本机处在 apart/rewound 尚未跟上主干撤回时，本机中心仍认为改动已关但服务器已重开：
            // 不记已导入，留在 down_dirty 里等本机跟上主干后补导。
            Some("closed") if state == "open" => done = false,
            Some("closed") => m.state.set_imported(change, v, seq, true)?,
            // 基线还不在本机主干上（本机主干还没跟上）：下次再拿。
            Some("invalid") => done = false,
            _ => crate::machine::checked(said).map(|_| ())?,
        }
        let _ = m.run.git(&["update-ref", "-d", &tmp]);
    }
    if done && state == "open" && had_closed {
        let (v, s, _) = m.state.imported(change)?.unwrap_or_default();
        m.state.set_imported(change, &v, s, false)?;
    } else if state != "open" && (added || had.is_some()) {
        // 幂等关闭：即使缓存里曾记过 closed=1（之后经主干撤回重开），也确保本机中心关闭它。
        let reason = shown["change"]["close_reason"].as_str().unwrap_or("closed");
        m.local(json!({"op": "close", "change": change, "reason": reason}))?;
        let (v, s, _) = m.state.imported(change)?.unwrap_or_default();
        m.state.set_imported(change, &v, s, true)?;
    }
    if done {
        m.state.clean("down_dirty", change)?;
    }
    Ok(added)
}

/// 服务器主干拉回来的引用，`status` 用。
pub fn upstream_main(m: &Machine) -> Result<Option<String>> {
    m.run.rev(UPSTREAM_MAIN)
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

/// 服务器上关掉了本机发的改动：本机最新版等于已送出版本且没有在途请求时跟着关；
/// 本机已有未送新版本时不关，记 `server_closed:<改动>` 警报；有在途请求时留待请求结束后再看。
fn sync_own_closed(m: &mut Machine, change: &str, server_shown: &Value) -> Result<()> {
    let alarm_kind = format!("server_closed:{change}");
    let server_state = server_shown["change"]["state"].as_str().unwrap_or("open");
    if server_state == "open" {
        m.state.clear_alarm(&alarm_kind)?;
        m.state.clean("down_dirty", change)?;
        return Ok(());
    }
    let local = m.run.request(&json!({"op": "show", "id": change}));
    if local["ok"] != true {
        if local["error"] == "not_found" {
            m.state.clear_alarm(&alarm_kind)?;
            m.state.clean("down_dirty", change)?;
            return Ok(());
        }
        return crate::machine::checked(local).map(|_| ());
    }
    let local_state = local["change"]["state"].as_str().unwrap_or("open");
    let server_ver = server_shown["version"]["commit"].as_str().unwrap_or("");
    let sent_ver = m
        .state
        .sent(change)?
        .map(|(v, _)| v)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| server_ver.to_string());
    if local_state != "open" {
        if !sent_ver.is_empty() {
            m.state.set_sent(change, &sent_ver, true)?;
        }
        m.state.clear_alarm(&alarm_kind)?;
        m.state.clean("down_dirty", change)?;
        return Ok(());
    }
    let local_ver = local["version"]["commit"].as_str().unwrap_or("");
    let reason = server_shown["change"]["close_reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("closed");
    if local_ver != sent_ver {
        note_server_closed_alarm(m, change, Some(reason))?;
        m.state.clean("down_dirty", change)?;
        return Ok(());
    }
    if has_in_flight_request(m, change, &local)? {
        return Ok(());
    }
    let closed = m.local(json!({
        "op": "close",
        "change": change,
        "reason": reason,
        "unless_queued": true,
    }))?;
    if closed["change"]["state"].as_str() == Some("open") {
        return Ok(());
    }
    if !sent_ver.is_empty() {
        m.state.set_sent(change, &sent_ver, true)?;
    }
    m.state.clear_alarm(&alarm_kind)?;
    m.state.clean("down_dirty", change)?;
    Ok(())
}

/// 改动在本机队列或本插件请求表里是否还有在途落地请求。
fn has_in_flight_request(m: &Machine, change: &str, local_shown: &Value) -> Result<bool> {
    let q = &local_shown["queue"];
    if q["reverts"].is_null()
        && q["to"].is_null()
        && matches!(
            q["state"].as_str(),
            Some("queued" | "asking" | "landing" | "waiting")
        )
    {
        return Ok(true);
    }
    let pending = m.state.requests(&[
        "new",
        "sending",
        "sent",
        "cancel_pending",
        "settling",
        "noop",
        "canceling",
        "denied",
    ])?;
    Ok(pending.iter().any(|r| r.change == change && r.is_land()))
}
