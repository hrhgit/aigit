//! 往上送：本机 `main` 分支上的提交、本机改动最新的一版和关掉、落地请求。

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::machine::{LOCAL_SEQ, MACHINE_KEY, Machine, Report};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};

/// 拉回来的服务器主干放在这里。
pub const UPSTREAM_MAIN: &str = "refs/aigit/upstream/main";

/// 服务器的主干拉到 `UPSTREAM_MAIN`（和上次拉到的不一样时才拉）。
pub fn fetch_main(m: &Machine, link: &mut dyn Link) -> Result<Option<String>> {
    let have = m.run.rev(UPSTREAM_MAIN)?;
    if m.server_main.is_none() || have != m.server_main {
        link.fetch(&[format!("+{MAIN_REF}:{UPSTREAM_MAIN}")])?;
    }
    m.run.rev(UPSTREAM_MAIN)
}

/// 本机主干有服务器没有的提交（本机 `main` 分支上用 git 做的）：推上去并进服务器的主干。
pub fn main(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let Some(local) = m.run.rev(MAIN_REF)? else {
        return Ok(());
    };
    let Some(server) = fetch_main(m, link)? else {
        return Ok(());
    };
    if m.run.is_ancestor(&local, &server)? {
        return Ok(());
    }
    let id = m.machine_id()?.unwrap_or_else(|| "unknown".into());
    link.push(&[format!("+{local}:refs/aigit/upstream/in/{id}")])?;
    let said = link.call(json!({"op": "main_in", "commit": local, "machine": id}))?;
    match answer(&said) {
        Ok(v) => {
            m.server_main = v["main"].as_str().map(String::from);
            m.state.clear_alarm("main_conflict")?;
        }
        Err((code, msg)) => {
            let paths = said["data"]["paths"].clone();
            let text = format!("本机主干送不上去（{code}）：{msg} {paths}");
            m.state
                .alarm("main_conflict", &text, aigit_plugin_kit::now())?;
        }
    }
    Ok(())
}

/// 读本机中心的新事件：有新版本、关掉了的改动记下来，等着送。
pub fn scan(m: &mut Machine) -> Result<()> {
    let me = m.machine_id()?;
    loop {
        let since = m.state.seq(LOCAL_SEQ)?;
        let got = m.local(json!({"op": "events", "since": since, "limit": 1000}))?;
        let events = got["events"].as_array().cloned().unwrap_or_default();
        let next = got["next"].as_i64().unwrap_or(since);
        let mut dirty = vec![];
        for e in &events {
            let Some(change) = e["change"].as_str() else {
                continue;
            };
            if !matches!(e["kind"].as_str(), Some("version" | "closed")) {
                continue;
            }
            // 别的机器的（拿进来的）不往上送。
            let by = e["data"]["who"]["machine_id"].as_str();
            if let (Some(me), Some(by)) = (&me, by)
                && me != by
            {
                continue;
            }
            dirty.push(change.to_string());
        }
        m.state.note_dirty("up_dirty", &dirty, LOCAL_SEQ, next)?;
        if events.len() < 1000 {
            return Ok(());
        }
    }
}

/// 要送上去的那一版（最新的一版，和上次送的不一样时）。
fn to_send(m: &Machine, change: &str, shown: &Value) -> Result<Option<String>> {
    let (was, _) = m.state.sent(change)?.unwrap_or_default();
    Ok(shown["version"]["commit"]
        .as_str()
        .filter(|latest| *latest != was && shown["dir"]["gone"].is_boolean())
        .map(str::to_string))
}

fn version_ref(change: &str, version: &str) -> String {
    format!("{version}:refs/aigit/v/{change}/{version}")
}

/// 送一个本机改动：最新的一版，关了就也关掉。返回送了几个版本。`shown` 是
/// 本机中心 `latest` 给它的那一项；`pushed`：那一版已经推上去了。
pub fn send_change(
    m: &mut Machine,
    link: &mut dyn Link,
    change: &str,
    shown: &Value,
    pushed: bool,
    report: &mut Report,
) -> Result<usize> {
    if shown["ok"] != true {
        if shown["error"] == "not_found" {
            m.state.clean("up_dirty", change)?;
            m.state.clear_alarm(&format!("send:{change}"))?;
            return Ok(0);
        }
        crate::machine::checked(shown.clone())?;
    }
    let dir = &shown["dir"];
    // 目录在别的机器上（拿进来的改动）：不是本机的。
    if dir["gone"].is_null() {
        m.state.clean("up_dirty", change)?;
        m.state.clear_alarm(&format!("send:{change}"))?;
        return Ok(0);
    }
    // 过渡兼容：旧版内核 `{"op":"main"}` 未返回 `machine` 时从本机改动的 `dir.machine` 学；
    // 确认不再兼容不返回 `main.machine` 的旧内核后可删除。
    if let Some(id) = dir["machine"].as_str()
        && m.machine_id()?.as_deref() != Some(id)
    {
        m.state.set_meta(MACHINE_KEY, id)?;
    }
    let sent = m.state.sent(change)?;
    let (mut was, closed) = sent.clone().unwrap_or_default();
    let mut count = 0;
    if let Some(latest) = shown["version"]["commit"].as_str()
        && was != latest
    {
        if !pushed {
            link.push(&[version_ref(change, latest)])?;
        }
        for _ in 0..2 {
            let mut req = json!({
                "op": "publish", "change": change, "commit": latest, "dir": dir,
                "request_id": format!("up/pub/{latest}/{was}"),
            });
            if sent.is_some() {
                req["previous"] = json!(was);
            }
            let said = link.call(req)?;
            match answer(&said) {
                Ok(_) => {
                    m.state.set_sent(change, latest, false)?;
                    count += 1;
                    break;
                }
                // 上次送上去的那一版这里没记上（送到一半被杀了）：接着它送。
                Err((code, _)) if code == "stale" => {
                    let theirs = said["data"]["latest"].as_str().unwrap_or("").to_string();
                    // 少见：`latest` 不带全部版本，这时再问一次本机的 `show`。
                    let all = m.local(json!({"op": "show", "id": change}))?;
                    let ours = all["all_versions"]
                        .as_array()
                        .is_some_and(|all| all.iter().any(|v| v["commit"] == json!(theirs)));
                    if !ours || theirs == was {
                        return report_error(&said);
                    }
                    was = theirs;
                }
                Err((code, _)) if code == "closed" => {
                    m.state.set_sent(change, latest, true)?;
                    break;
                }
                Err(_) => return report_error(&said),
            }
        }
    }
    let state = shown["change"]["state"].as_str().unwrap_or("open");
    let (version, now_closed) = m.state.sent(change)?.unwrap_or_default();
    if state != "open" && !closed && !now_closed && m.state.sent(change)?.is_some() {
        let reason = shown["change"]["close_reason"].as_str().unwrap_or("closed");
        let req = json!({"op": "close", "change": change, "reason": reason,
            "request_id": format!("up/close/{change}")});
        let said = link.call(req)?;
        if answer(&said).is_err() && said["error"] != "not_found" {
            return report_error(&said);
        }
        m.state.set_sent(change, &version, true)?;
        report.closed += 1;
    }
    m.state.clean("up_dirty", change)?;
    m.state.clear_alarm(&format!("send:{change}"))?;
    Ok(count)
}

fn report_error<T>(said: &Value) -> Result<T> {
    crate::machine::checked(said.clone()).map(|_| unreachable!("checked an error"))
}

/// 送所有记下的本机改动。一批改动的最新一版只问本机中心一次，要送的版本
/// 一次推上去。一个改动送不上（服务器不收）不挡别的，记一条警报。
pub fn send_changes(m: &mut Machine, link: &mut dyn Link, report: &mut Report) -> Result<usize> {
    let mut count = 0;
    let dirty = m.state.dirty("up_dirty")?;
    for chunk in dirty.chunks(batch::MAX) {
        let shown = batch::local(m, chunk)?;
        let mut refspecs = vec![];
        for (change, item) in chunk.iter().zip(&shown) {
            if let Some(version) = to_send(m, change, item)? {
                refspecs.push(version_ref(change, &version));
            }
        }
        if !refspecs.is_empty() {
            link.push(&refspecs)?;
        }
        for (change, item) in chunk.iter().zip(&shown) {
            match send_change(m, link, change, item, true, report) {
                Ok(n) => {
                    m.state.clear_alarm(&format!("send:{change}"))?;
                    count += n;
                }
                Err(e) if e.code == "offline" => return Err(e),
                Err(e) => {
                    let text = format!("改动 {change} 送不上去：{}", e.message);
                    m.state
                        .alarm(&format!("send:{change}"), &text, aigit_plugin_kit::now())?;
                }
            }
        }
    }
    Ok(count)
}

/// 把还没送上去的落地请求送到服务器排队。请求号用本机队列的号和版本，重发不会排两次。
pub fn send_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    forward_cancels(m, link)?;
    let mut count = 0;
    for r in m.state.requests(&["new"])? {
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
                .move_request(r.entry, &r.version, "new", "denied", None, why)?;
            continue;
        }
        // 服务器上已经排着或落了（回答丢了、请求号过期了）：认下，不再排一次。
        if let Some(found) = already_asked(link, &r.change, &r.version)? {
            let (to, entry) = found;
            m.state
                .move_request(r.entry, &r.version, "new", to, entry, "")?;
            count += 1;
            continue;
        }
        let id = m.machine_id()?.unwrap_or_default();
        // 说明和要不要列文件照本机那条请求，落地提交在服务器上做。
        let asked = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        let req = json!({
            "op": "enqueue", "change": r.change, "version": r.version,
            "message": asked["message"].as_str().unwrap_or(""),
            "files": asked["files"].as_i64().unwrap_or(0),
            "request_id": format!("up/{id}/{}/{}", r.entry, r.version),
        });
        let said = link.call(req)?;
        match answer(&said) {
            Ok(v) => {
                let entry = v["entry"].as_i64();
                m.state
                    .move_request(r.entry, &r.version, "new", "sent", entry, "")?;
                count += 1;
            }
            Err((code, msg)) => {
                let why = format!("服务器不收这个落地请求（{code}）：{msg}");
                m.state
                    .move_request(r.entry, &r.version, "new", "denied", None, &why)?;
            }
        }
    }
    Ok(count)
}

/// 服务器上这一版是不是已经在排（`sent` 和它的号）或已经落了（`landed`）。
fn already_asked(
    link: &mut dyn Link,
    change: &str,
    version: &str,
) -> Result<Option<(&'static str, Option<i64>)>> {
    let said = link.call(json!({"op": "queue"}))?;
    let q = crate::machine::checked(said)?;
    let entries = q["entries"].as_array().cloned().unwrap_or_default();
    let mine =
        |e: &&Value| e["change"] == change && e["version"] == version && e["reverts"].is_null();
    if let Some(e) = entries.iter().find(mine) {
        return Ok(Some(("sent", e["entry"].as_i64())));
    }
    let said = link.call(json!({"op": "show", "id": change}))?;
    let landed = answer(&said)
        .ok()
        .and_then(|v| v["landed"].as_array().cloned())
        .unwrap_or_default();
    let done = landed
        .iter()
        .any(|l| l["version"] == version && l["reverted"].is_null());
    Ok(done.then_some(("landed", None)))
}

/// 本机原位换掉的旧版本：把服务器上还在排的旧请求取消，免得旧版还能落地。
fn cancel_superseded(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let items = m.state.superseded()?;
    if items.is_empty() {
        return Ok(());
    }
    let mut queue_cache: Option<Vec<Value>> = None;
    for item in items {
        let target = match item.server_entry {
            Some(se) => Some(se),
            None => {
                if queue_cache.is_none() {
                    let said = link.call(json!({"op": "queue"}))?;
                    let q = crate::machine::checked(said)?;
                    queue_cache = Some(q["entries"].as_array().cloned().unwrap_or_default());
                }
                queue_cache.as_ref().and_then(|entries| {
                    entries
                        .iter()
                        .find(|e| {
                            e["change"] == item.change.as_str()
                                && e["version"] == item.version.as_str()
                                && e["reverts"].is_null()
                        })
                        .and_then(|e| e["entry"].as_i64())
                })
            }
        };
        if let Some(se) = target {
            let req = json!({"op": "cancel", "entry": se, "request_id": format!("up/cancel/{se}")});
            let said = link.call(req)?;
            if answer(&said).is_err() && said["error"] != "not_found" {
                return report_error(&said);
            }
        }
        m.state.clear_superseded(item.id)?;
    }
    Ok(())
}

/// 本机取消或原位换掉版本的请求：已经送上去的，服务器上也取消。
fn forward_cancels(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    for r in m.state.requests(&["new", "sent"])? {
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
        if let Some(entry) = r.server_entry.filter(|_| r.state == "sent") {
            let req =
                json!({"op": "cancel", "entry": entry, "request_id": format!("up/cancel/{entry}")});
            let said = link.call(req)?;
            if answer(&said).is_err() && said["error"] != "not_found" {
                return report_error(&said);
            }
        } else if replaced {
            m.state.note_superseded(&r.change, &r.version, None)?;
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
    for r in m.state.requests(&["sent"])? {
        let Some(entry) = r.server_entry else {
            continue;
        };
        let said = link.call(json!({"op": "entry", "entry": entry}))?;
        let Ok(e) = answer(&said) else { continue };
        let reason = denial(e);
        match e["state"].as_str() {
            Some("landed") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "landed", None, "")?;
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
