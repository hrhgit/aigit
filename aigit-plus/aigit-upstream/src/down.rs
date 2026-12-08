//! 往下拿：服务器的主干、别的机器的改动、给本机目录的信。

use crate::Result;
use crate::batch;
use crate::link::{Link, answer};
use crate::machine::{Machine, SERVER_SEQ};
use crate::mail::Mail;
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
    // 带着读到的旧位置：这中间本机主干被动过就不移，下次再看。
    let out = m.run.git(&["update-ref", MAIN_REF, &server, &local])?;
    if out.code != 0 {
        return Ok(false);
    }
    m.state.clear_alarm("apart")?;
    // 本机中心认下新主干：记下落地，排着的请求记成已落地，main 分支跟上。
    m.local(json!({"op": "main"}))?;
    Ok(true)
}

/// 新机器首次同步：不从事件 0 翻完历史所有已关闭改动，只按服务器此刻仍开着的改动
/// （`{"op":"changes","all":false}`）记进 `down_dirty`，并把 `SERVER_SEQ` 置到 `last_event`；
/// 之后的 `down::scan` 会补齐 `last_event` 之后的新事件。
pub fn bootstrap_open(m: &mut Machine, link: &mut dyn Link, last_event: i64) -> Result<()> {
    if last_event <= 0 {
        return m.state.set_meta(SERVER_SEQ, "0");
    }
    let me = m.machine_id()?;
    let said = link.call(json!({"op": "changes", "all": false}))?;
    let got = crate::machine::checked(said)?;
    let mut dirty = vec![];
    for c in got["changes"].as_array().into_iter().flatten() {
        let Some(id) = c["id"].as_str() else {
            continue;
        };
        let by = c["who"]["machine_id"].as_str();
        if me.is_some() && by == me.as_deref() {
            continue;
        }
        dirty.push(id.to_string());
    }
    m.state
        .note_dirty("down_dirty", &dirty, SERVER_SEQ, last_event)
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

/// 取信箱里给本机的信，在那个目录里跑，跑完回报。同一封只跑一次。
pub fn mail(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    let Some(me) = m.machine_id()? else {
        return Ok(0);
    };
    let said = link.call(json!({"op": "mail", "machine": me}))?;
    let got = crate::machine::checked(said)?;
    let mut count = 0;
    let mut deferred_err = None;
    for v in got["mail"].as_array().cloned().unwrap_or_default() {
        let Some(mail) = Mail::from_json(&v) else {
            continue;
        };
        if m.state.mail_result(mail.id)?.is_none() {
            match check_mail_dir(&m.run, &mail) {
                MailDir::Ready => {
                    if m.state.take_mail(mail.id)? {
                        let (state, result) = exec_mail(m, &mail);
                        m.state.finish_mail(mail.id, state, &result)?;
                        count += 1;
                    }
                }
                MailDir::Gone(reason) => {
                    if m.state.take_mail(mail.id)? {
                        m.state.finish_mail(mail.id, "dir_gone", &reason)?;
                        count += 1;
                    }
                }
                MailDir::Retry(err) => {
                    // 本机 `show` 瞬时失败（如锁忙）：不取信、不误报 dir_gone，留待下次同步重试。
                    if deferred_err.is_none() {
                        deferred_err = Some(err);
                    }
                    continue;
                }
            }
        }
        let (mut state, mut result, _) = m.state.mail_result(mail.id)?.unwrap_or_default();
        if state == "running" {
            // 跑到一半本机服务被杀了：不知道跑没跑完，不再跑第二遍，明确报成中断
            // （`aborted`）。最多跑一次，中断的信留在服务器的警报里，由放信的插件或人来管。
            state = "aborted".into();
            result = "中断：本机服务在跑这封信时被停掉，不知道跑完了没有，没有再跑".into();
            m.state.finish_mail(mail.id, &state, &result)?;
        }
        let req = json!({"op": "mail_done", "mail": mail.id, "state": state, "result": result});
        let said = link.call(req)?;
        if said["ok"] == true {
            m.state.mail_reported(mail.id)?;
        }
    }
    let _ = m
        .state
        .prune_mail(aigit_plugin_kit::now() - crate::local::MAIL_KEEP_SECS);
    if let Some(err) = deferred_err {
        return Err(err);
    }
    Ok(count)
}

enum MailDir {
    Ready,
    Gone(String),
    Retry(crate::Error),
}

/// 查本机中心确认信写明的目录还在不在：只有 `not_found` 或目录确实没了才算 `dir_gone`，
/// 别的瞬时错误（锁忙、拉起失败等）留待下次重试，绝不把可执行的信判死。
fn check_mail_dir(run: &crate::run::Runner, mail: &Mail) -> MailDir {
    let shown = run.request(&json!({"op": "show", "id": mail.change}));
    if shown["ok"] != true {
        if shown["error"] == "not_found" {
            return MailDir::Gone(format!(
                "改动 {} 不在本机，目录 {} 已经没了",
                aigit_plugin_kit::short_id(&mail.change),
                mail.path
            ));
        }
        let err = crate::machine::checked(shown)
            .err()
            .unwrap_or_else(|| crate::Error::new("aigit", "查询本机改动失败"));
        return MailDir::Retry(err);
    }
    let dir = &shown["dir"];
    let here = dir["path"].as_str() == Some(mail.path.as_str()) && dir["gone"] == false;
    if !here || !std::path::Path::new(&mail.path).is_dir() {
        return MailDir::Gone(format!("目录 {} 已经没了", mail.path));
    }
    MailDir::Ready
}

/// 在已核对存在的目录里跑那条 aigit 命令。
fn exec_mail(m: &Machine, mail: &Mail) -> (&'static str, String) {
    let runner = m.run.at(std::path::Path::new(&mail.path));
    let mut args = vec!["-C", mail.path.as_str()];
    args.extend(mail.args.iter().map(String::as_str));
    match runner.aigit_out(&args, None) {
        Ok(out) if out.code == 0 => ("done", out.text()),
        Ok(out) => (
            "failed",
            format!("退出码 {}：{}{}", out.code, out.text(), out.stderr.trim()),
        ),
        Err(e) => ("failed", e.message),
    }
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
        "settling",
        "noop",
        "canceling",
        "denied",
    ])?;
    Ok(pending.iter().any(|r| r.change == change && r.is_land()))
}
