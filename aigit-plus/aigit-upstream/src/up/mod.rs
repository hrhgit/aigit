//! 往上送：本机 `main` 分支上的提交、本机改动最新的一版和关掉、落地和撤回请求。

mod requests;

pub use requests::{check_requests, send_requests};

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::machine::{LOCAL_SEQ, MACHINE_KEY, Machine, Report};
use crate::mainline;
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
    let server = m.run.rev(UPSTREAM_MAIN)?;
    if let Some(server) = &server {
        mainline::note_server_main(&m.run, server)?;
    }
    Ok(server)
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
        m.state.clear_alarm("rewound")?;
        m.state.clear_alarm("main_conflict")?;
        return Ok(());
    }
    // 服务器主干被 git 退回了，本机主干还带着退掉的提交：不送回去，等人处理。
    if let Some(seen) = mainline::carries_dropped(&m.run, &local, &server)? {
        let short = aigit_plugin_kit::short_id;
        let text = format!(
            "服务器主干从 {} 退回到了 {}，本机主干 {} 还带着退掉的提交：本机主干先不送也不跟。\
             要跟服务器：在检出 main 的目录里 git reset --keep {UPSTREAM_MAIN}（没有目录检出 main 时 \
             git branch -f main {UPSTREAM_MAIN}），下一条 aigit 命令把本机主干带过去",
            short(&seen),
            short(&server),
            short(&local)
        );
        return m.state.alarm("rewound", &text, aigit_plugin_kit::now());
    }
    m.state.clear_alarm("rewound")?;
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

pub(crate) fn report_error<T>(said: &Value) -> Result<T> {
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
