//! 往上送：本机 `main` 分支上的提交、本机改动最新的一版和关掉、落地和撤回请求。

mod requests;

pub use requests::{
    CancelServerOutcome, CancelTarget, cancel_request_on_server, check_requests,
    find_and_cancel_on_server, late_cancel_reason, recover_waiting, send_requests,
    shared_cancel_reason,
};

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
        mainline::note_server_main(&m.run, server, have.as_deref())?;
    }
    Ok(server)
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
    // 本机 main 分支停在解决冲突后的合并提交上（带着服务器主干的真落地）时，
    // 由 upstream 担保 `refs/aigit/upstream/main` 能到的落地提交，请本机内核前进。
    if let Some(branch) = info["mirror"]["at"].as_str()
        && branch != local
        && m.run.is_ancestor(&local, branch)?
        && mainline::carries_from(&m.run, branch, &server, &local)?
    {
        let said = m.run.request(&json!({
            "op": "advance",
            "commit": branch,
            "base": local,
            "landings_from": UPSTREAM_MAIN,
        }));
        match answer(&said) {
            Ok(v) => {
                if let Some(new_local) = v["main"].as_str() {
                    local = new_local.to_string();
                }
            }
            Err((code, msg)) => {
                let text = format!("本机主干接不住分支上的提交（{code}）：{msg}");
                return m
                    .state
                    .alarm("main_conflict", &text, aigit_plugin_kit::now());
            }
        }
    }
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
             要跟服务器：运行 aigit upstream reset（一次把本机 main、主干和已见位置对齐到 {UPSTREAM_MAIN}）",
            short(&seen),
            short(&server),
            short(&local)
        );
        return m.state.alarm("rewound", &text, aigit_plugin_kit::now());
    }
    m.state.clear_alarm("rewound")?;
    let id = m.machine_id()?.unwrap_or_else(|| "unknown".into());
    link.push(&[format!("+{local}:refs/aigit/upstream/in/{id}")])?;
    // 带着看到的服务器主干：中间被退回过，服务器不收（`advance` 的 `base`）。
    let said =
        link.call(json!({"op": "main_in", "commit": local, "machine": id, "base": server}))?;
    match answer(&said) {
        Ok(v) => {
            if let Some(new_main) = v["main"].as_str().map(String::from) {
                m.server_main = Some(new_main.clone());
                // `main_in` 成功后立刻落盘 `UPSTREAM_MAIN` 与 `SEEN_MAIN`，
                // 避免后续步骤失败未跑到 `follow_main`、期间服务器退回导致重推。
                if m.run.rev(&new_main)?.is_some() {
                    m.run.git_ok(&["update-ref", UPSTREAM_MAIN, &new_main])?;
                    mainline::note_server_main(&m.run, &new_main, None)?;
                } else {
                    fetch_main(m, link)?;
                }
            }
            m.state.clear_alarm("main_conflict")?;
        }
        Err((code, msg)) if code == "rewound" => {
            m.state.alarm("rewound", &msg, aigit_plugin_kit::now())?;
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

/// `up::scan` 只用 `version`、`closed`、`reverted` 和 `waiting`（补记断电漏写的请求），
/// 其余高频事件由内核在 SQL 里排除。
const UP_EXCLUDE: [&str; 12] = [
    "opened",
    "conflict_found",
    "conflict_cleared",
    "main_advanced",
    "landed",
    "landings_dropped",
    "enqueued",
    "candidate",
    "rejected",
    "canceled",
    "noop",
    "queue_alarm",
];

/// 读本机中心的新事件：有新版本、关掉了、被撤回重开的改动记下来等着送；
/// 顺带补回 `state.db` 漏记的本机 `waiting` 请求。
pub fn scan(m: &mut Machine) -> Result<()> {
    let me = m.machine_id()?;
    loop {
        let since = m.state.seq(LOCAL_SEQ)?;
        let got = m.local(json!({
            "op": "events",
            "since": since,
            "limit": 1000,
            "exclude": UP_EXCLUDE,
        }))?;
        let events = got["events"].as_array().cloned().unwrap_or_default();
        let next = got["next"].as_i64().unwrap_or(since);
        let mut dirty = vec![];
        let mut reopened = vec![];
        let mut waiting = vec![];
        for e in &events {
            let kind = e["kind"].as_str().unwrap_or("");
            if kind == "waiting" && e["data"]["by"] == crate::NAME {
                if let Some(entry) = e["data"]["entry"].as_i64() {
                    waiting.push(entry);
                }
                continue;
            }
            let Some(change) = e["change"].as_str() else {
                continue;
            };
            if kind == "reverted" {
                let seq = e["seq"].as_i64().unwrap_or(next);
                reopened.push((change.to_string(), seq));
                continue;
            }
            if !matches!(kind, "version" | "closed") {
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
        m.state
            .note_dirty_reopened("up_dirty", &dirty, &reopened, LOCAL_SEQ, next)?;
        for entry in waiting {
            if m.state.request(entry)?.is_none() {
                requests::recover_one_waiting(m, entry)?;
            }
        }
        if events.len() < 1000 {
            return Ok(());
        }
    }
}

/// 改动 `change` 要按先后顺序送到服务器的版本：先送尚未送上且早于 `latest` 的待落地中间版，
/// 再送 `latest` 本身，保证服务器上的 `seq` 顺序不倒挂。
fn versions_to_send(m: &Machine, change: &str, shown: &Value) -> Result<Vec<String>> {
    if !shown["dir"]["gone"].is_boolean() {
        return Ok(vec![]);
    }
    let Some(latest) = shown["version"]["commit"].as_str() else {
        return Ok(vec![]);
    };
    let (was, _) = m.state.sent(change)?.unwrap_or_default();
    let mut out = pending_intermediate_versions(m, change, latest, &was)?;
    if latest != was {
        out.push(latest.to_string());
    }
    Ok(out)
}

/// 找出本机还在等送上去的落地请求里，早于 `latest` 且晚于 `was` 的中间版本（按本机 `seq` 升序）。
fn pending_intermediate_versions(
    m: &Machine,
    change: &str,
    latest: &str,
    was: &str,
) -> Result<Vec<String>> {
    let wanted: Vec<String> = m
        .state
        .requests(&["new", "sending"])?
        .into_iter()
        .filter(|r| r.is_land() && r.change == change && r.version != latest && r.version != was)
        .map(|r| r.version)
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
        if wanted.iter().any(|w| w == c) && !out.iter().any(|x| x == c) {
            out.push((*c).to_string());
        }
    }
    Ok(out)
}

fn version_ref(change: &str, version: &str) -> String {
    format!("{version}:refs/aigit/v/{change}/{version}")
}

/// 往服务器发一个版本；遇到 `stale` 且对方最新一版也在本机历史里时接上重试一次。
/// 返回 `Ok(PublishOutcome)` 区分成功发送、服务器已关（中止后续版本）与跳过。
#[allow(clippy::too_many_arguments)]
fn publish_one(
    m: &Machine,
    link: &mut dyn Link,
    change: &str,
    version: &str,
    dir: &Value,
    local_open: bool,
    was: &mut String,
    has_sent: &mut bool,
    pushed: bool,
) -> Result<(bool, bool)> {
    if !pushed {
        link.push(&[version_ref(change, version)])?;
    }
    for _ in 0..2 {
        let mut req = json!({
            "op": "publish", "change": change, "commit": version, "dir": dir,
            "request_id": format!("up/pub/{version}/{was}"),
        });
        if *has_sent {
            req["previous"] = json!(was.as_str());
        }
        let said = link.call(req)?;
        match answer(&said) {
            Ok(v) => {
                let server_open = v["change"]["state"].as_str().unwrap_or("open") == "open";
                m.state.set_sent(change, version, false)?;
                *was = version.to_string();
                *has_sent = true;
                if server_open {
                    m.state.clear_alarm(&format!("server_closed:{change}"))?;
                } else {
                    // 该版本已在服务器上且服务器已关改动：交给本次同步的 `down::import` 决定跟着关或报警。
                    m.state.mark_dirty("down_dirty", change)?;
                }
                return Ok((true, false));
            }
            // 上次送上去的那一版这里没记上（送到一半被杀了）：接着它送。
            Err((code, _)) if code == "stale" => {
                let theirs = said["data"]["latest"].as_str().unwrap_or("").to_string();
                let all = m.local(json!({"op": "show", "id": change}))?;
                let ours = all["all_versions"]
                    .as_array()
                    .is_some_and(|all| all.iter().any(|v| v["commit"] == json!(theirs)));
                if !ours || theirs == *was {
                    return report_error(&said);
                }
                *was = theirs;
                *has_sent = true;
            }
            Err((code, _)) if code == "closed" => {
                if local_open {
                    // 服务器已关改动，但本机仍有未送出的新版本：不覆盖 `sent`，记警报而不静默关改动。
                    crate::down::note_server_closed_alarm(m, change, None)?;
                } else {
                    let recorded = if was.is_empty() {
                        version
                    } else {
                        was.as_str()
                    };
                    m.state.set_sent(change, recorded, true)?;
                    m.state.clear_alarm(&format!("server_closed:{change}"))?;
                }
                return Ok((false, true));
            }
            Err(_) => return report_error(&said),
        }
    }
    Ok((false, false))
}

/// 送一个本机改动：按需先送待落地的中间版、再送最新一版，关了就也关掉。返回送了几个版本。
/// `shown` 是本机中心 `latest` 给它的那一项；`pushed`：要送的版本已经推上去了。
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
    // 过渡兼容（2027-03-01 后可删）：旧版内核 `{"op":"main"}` 未返回 `machine` 时从本机改动的 `dir.machine` 学；
    // 确认不再兼容不返回 `main.machine` 的旧内核后可删除。
    if let Some(id) = dir["machine"].as_str()
        && m.machine_id()?.as_deref() != Some(id)
    {
        m.state.set_meta(MACHINE_KEY, id)?;
    }
    let state = shown["change"]["state"].as_str().unwrap_or("open");
    let local_open = state == "open";
    let sent = m.state.sent(change)?;
    let mut has_sent = sent.is_some();
    let (mut was, _) = sent.unwrap_or_default();
    let mut count = 0;
    for version in versions_to_send(m, change, shown)? {
        let (sent_one, server_closed) = publish_one(
            m,
            link,
            change,
            &version,
            dir,
            local_open,
            &mut was,
            &mut has_sent,
            pushed,
        )?;
        if sent_one {
            count += 1;
        }
        if server_closed {
            break;
        }
    }
    if !local_open {
        m.state.clear_alarm(&format!("server_closed:{change}"))?;
    }
    if let Some((version, now_closed, reopen_seq)) = m.state.sent_info(change)? {
        if state == "open" && now_closed {
            m.state.set_sent(change, &version, false)?;
        } else if state != "open" && !now_closed {
            let reason = shown["change"]["close_reason"].as_str().unwrap_or("closed");
            // 带上最近一次重开事件号，避免撤回重开后再次关闭撞上 7 天内的旧请求号缓存。
            let req = json!({
                "op": "close", "change": change, "reason": reason,
                "request_id": format!("up/close/{change}/{reopen_seq}/{reason}"),
            });
            let said = link.call(req)?;
            if answer(&said).is_err() && said["error"] != "not_found" {
                return report_error(&said);
            }
            m.state.set_sent(change, &version, true)?;
            report.closed += 1;
        }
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
            for version in versions_to_send(m, change, item)? {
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
