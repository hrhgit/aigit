//! 做一张卡：认领、启动 agent、等它退出、收场。

mod batch;

use crate::{Files, quota, repair, slot};
use aigit_plugin_kit::log::{self, Level};
use aigit_plugin_kit::{
    Error, Result, aigit, center, err,
    fsutil::FileLock,
    git::Git,
    now,
    platform::{self, ProcessGroupChild},
};
pub use batch::cards;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

/// 没正常退出时，隔这么多秒再接着做。没落地的马上接着做，也算一次。
const RETRY: &str = "10,60,300";
/// 叫停后给 agent 这么久自己退出，再强行结束。
const GRACE: Duration = Duration::from_secs(3);
const STOP_WAIT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(200);

fn run(
    git: &Git,
    cwd: &Path,
    files: &Files,
    id: &str,
    running: &FileLock,
    mut state: batch::State,
    mut wait: quota::Wait,
) -> Result<()> {
    // 收场的同时可能有人叫继续，那时这边还占着锁，别人接不了，所以自己再看一眼。
    while state.card["wanted"] == true {
        let mut attempt = state.card.clone();
        let error = work(git, cwd, files, running, &state, &mut attempt, &mut wait).err();
        if error
            .as_ref()
            .is_some_and(|e| e.is_code("rescheduled") || e.is_code("changed"))
        {
            state = batch::read(cwd, id)?;
            continue;
        }
        if error.as_ref().is_some_and(|e| {
            e.is_code("busy")
                || e.is_code("stopped")
                || e.is_code("handoff_waiting")
                || e.is_code("quota_wait")
        }) {
            // 另一张卡正在用原目录、交接版本尚未同步到本机，或被叫停时保留原状等待。
            return Ok(());
        }
        let mut args = vec![
            "card",
            "end",
            id,
            "--json",
            "--expect",
            text(&attempt, "dispatch_revision"),
        ];
        if let Some(error) = &error {
            writeln!(files.open_log(id)?, "任务卡 {id}：{error}")?;
            log::write(
                Level::Warn,
                Some(&error.code),
                &format!("任务卡 {id}：{error}"),
                None,
            );
            let flag = if error.is_code("repair_abandoned") {
                "--dropped"
            } else if error.is_code("no_result") || error.is_code("launch_blocked") {
                "--blocked"
            } else {
                "--error"
            };
            args.extend([flag, &error.message]);
        }
        if let Err(error) = center::command_json(cwd, &args) {
            if !error.is_code("changed") {
                return Err(error);
            }
        } else {
            remove(&files.quota(id))?;
        }
        state = batch::read(cwd, id)?;
    }
    Ok(())
}

/// 停下正在做的一张卡，等它真的停了再返回。
pub fn stop(files: &Files, id: &str) -> Result<()> {
    fs::write(files.stop(id), "")?;
    if gone(files, id)? {
        return Ok(());
    }
    // 派工进程可能先没了，剩下 agent 自己在跑。
    #[cfg(unix)]
    if let Ok(text) = fs::read_to_string(files.group(id))
        && let Some((group, started)) = text.split_once(' ')
        && let (Ok(group), Ok(started)) = (group.parse(), started.parse())
    {
        platform::finish_orphan_group(group, started, GRACE)?;
        if gone(files, id)? {
            return Ok(());
        }
    }
    err(
        "still_running",
        format!("任务卡 {id} 已经叫停，还没停下来，它做完手上这一步就停"),
    )
}

fn gone(files: &Files, id: &str) -> Result<bool> {
    let start = Instant::now();
    while files.running(id)? {
        if start.elapsed() > STOP_WAIT {
            return Ok(false);
        }
        thread::sleep(POLL);
    }
    Ok(true)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn check_stop(files: &Files, id: &str) -> Result<()> {
    if files.stop(id).exists() {
        return err("stopped", "被叫停了");
    }
    Ok(())
}

/// 等 agent 退出。叫停了就把它和它起的程序一起结束。
fn wait(
    files: &Files,
    id: &str,
    mut agent: ProcessGroupChild,
    deadline: Option<i64>,
) -> Result<ExitStatus> {
    fs::write(files.group(id), format!("{} {}", agent.id(), now()))?;
    loop {
        if let Some(status) = agent.try_wait()? {
            remove(&files.group(id))?;
            return Ok(status);
        }
        if let Err(stopped) = check_stop(files, id).and_then(|()| repair::check_deadline(deadline))
        {
            agent.finish(GRACE)?;
            remove(&files.group(id))?;
            return Err(stopped);
        }
        thread::sleep(POLL);
    }
}

fn show(cwd: &Path, id: &str) -> Result<Value> {
    Ok(batch::read(cwd, id)?.card)
}

/// A handed-off version is verified and adopted by the owner of the repair.
/// Only wait for work the exiting agent has actually submitted.
fn finish_repair(git: &Git, files: &Files, card: &str, id: &str, dir: &Path) -> Result<bool> {
    let mut submitted = None;
    loop {
        check_stop(files, card)?;
        let answer = repair::verify(&git.common_dir, id, None)?;
        let handoff = &answer["handoff"];
        match answer["state"].as_str() {
            Some("fixed") if handoff.is_object() => {
                repair::clear(files, dir)?;
                return Ok(true);
            }
            Some("abandoned") => {
                repair::clear(files, dir)?;
                return err("repair_abandoned", "已经放弃交回这项修复");
            }
            Some("verifying") => (),
            Some("broken") if handoff.is_object() => {
                let name = dir.to_string_lossy();
                if !handoff["joined"]
                    .as_array()
                    .is_some_and(|dirs| dirs.iter().any(|d| d == name.as_ref()))
                    || handoff["waiting"]
                        .as_array()
                        .is_some_and(|files| !files.is_empty())
                {
                    return Ok(false);
                }
                // The worker may exit before the version event reaches the verifier.
                if submitted.is_none() {
                    let published = center::command_json(dir, &["publish"])?;
                    submitted = published["carried_version"].as_str().map(str::to_owned);
                }
                let Some(version) = submitted.as_deref() else {
                    return Ok(false);
                };
                if handoff["checked"][name.as_ref()] == version {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn claim(
    cwd: &Path,
    card: &Value,
    slot: &slot::Slot,
    log: &Path,
    fresh_session: bool,
) -> Result<Value> {
    let (dir, log) = (slot.dir.to_string_lossy(), log.to_string_lossy());
    let mut args = vec![
        "card",
        "start",
        text(card, "id"),
        "--dir",
        &dir,
        "--log",
        &log,
        "--expect",
        text(card, "dispatch_revision"),
    ];
    if fresh_session {
        args.push("--fresh-session");
    }
    if slot.sync_dir && text(card, "dir").is_empty() {
        args.push("--sync-dir");
    }
    Ok(center::command_json(cwd, &args)?["card"].clone())
}

/// 一直做到 agent 正常退出、改动都落了地。没到这一步就给同一个会话发后续消息。
fn work(
    git: &Git,
    cwd: &Path,
    files: &Files,
    running: &FileLock,
    state: &batch::State,
    attempt: &mut Value,
    quota: &mut quota::Wait,
) -> Result<()> {
    let card = &state.card;
    if let Some(reason) = card["append_error"]["message"].as_str() {
        return err("launch_blocked", reason);
    }
    let id = text(card, "id");
    let log = files.log(id);
    let repair_id = repair::id(card);
    let deadline = match repair_id {
        Some(id) => match repair::start(git, id)? {
            Some(start) => Some(start.deadline),
            None => return Ok(()),
        },
        None => None,
    };
    let mut why = None;
    let slot = if card["state"] == "active" {
        let slot = slot::hold(files, text(card, "dir"))?;
        why = if !has_result(card) {
            Some(match (&card["order"], card["order"]["say"].as_str()) {
                (Value::Null, _) => "上一轮没做完就断了，可能是电脑重启或程序被关掉".into(),
                (_, None) => "上一轮停下了，现在继续".into(),
                (_, Some(say)) => format!("上一轮停下了，现在继续。发卡的补充：{say}"),
            })
        } else if let Some(repair_id) = repair_id
            && finish_repair(git, files, id, repair_id, &slot.dir)?
        {
            return Ok(());
        } else {
            slot::unlanded_until(&slot.dir, deadline)?
        };
        if why.is_none() {
            return Ok(());
        }
        slot
    } else {
        let slot = if !text(card, "dir").is_empty() {
            slot::hold(files, text(card, "dir"))?
        } else {
            slot::take(git, cwd, files, &state.claimed, deadline)?
        };
        if card["append"].is_string() {
            if state.claimed.get(&slot.dir).is_some() {
                return err("busy", "原目录正在执行另一张任务卡");
            }
            if let Some(reason) = slot::unlanded_until(&slot.dir, deadline)? {
                return err("launch_blocked", reason);
            }
        }
        if card["wait"]["reason"] == "quota" {
            why = Some("上一轮额度用完了，现在接着做".into());
        }
        slot
    };
    let retry = git.config("aigit-dispatch.retry")?;
    let mut pauses = retry
        .as_deref()
        .unwrap_or(RETRY)
        .split(',')
        .skip(quota.retries);
    let mut fresh = false;
    loop {
        let verified = if let Some(id) = repair_id {
            let Some(verification) = repair::start(git, id)? else {
                return Ok(());
            };
            Some(verification)
        } else {
            None
        };
        // 新卡的空闲目录里可能还留着上一张卡的请求。
        let session = if fresh || text(attempt, "dir").is_empty() {
            None
        } else {
            session(cwd, id)?
        };
        if attempt["resume_only"] == true && session.is_none() {
            return err("launch_blocked", "找不到原会话，无法按新配置续做");
        }
        check_stop(files, id)?;
        *attempt = claim(cwd, attempt, &slot, &log, session.is_none())?;
        if let Some(id) = repair_id {
            repair::mark(files, &slot.dir, id)?;
        } else if text(card, "dir").is_empty() {
            repair::clear(files, &slot.dir)?;
        }
        let started = now();
        let previous_turn = latest_turn(cwd, attempt, started, session.as_deref())?;
        let mut output = files.open_log(id)?;
        writeln!(
            output,
            "任务卡 {id} 开始执行 {}，换机代次 {}{}",
            text(attempt, "execution"),
            attempt["generation"],
            session
                .as_ref()
                .map_or_else(String::new, |s| format!("，续做会话 {s}")),
        )?;
        let log_offset = output.metadata()?.len();
        let status = launch(
            git,
            files,
            running,
            attempt,
            &slot.dir,
            why.as_deref(),
            session.as_deref(),
            verified.as_ref(),
        )?;
        // 本轮可以主动报阻塞或改为等另一张卡。即使正常退出也不能替它收场。
        let current = show(cwd, id)?;
        if current["dispatch_revision"] != attempt["dispatch_revision"] {
            return err("rescheduled", "任务卡已经重新安排");
        }
        let this_turn = latest_turn(cwd, &current, started, session.as_deref())?
            .filter(|turn| Some(turn) != previous_turn.as_ref());
        if let Some(code) = current["launch"]["error"].as_str() {
            return Err(launch_error(&current, code));
        }
        if !status.success() {
            let model = card["model"]
                .as_str()
                .or(verified.as_ref().and_then(|r| r.model.as_deref()));
            if quota.interrupted(git, files, &current, this_turn.as_ref(), model)? {
                return err("quota_wait", "等待额度恢复");
            }
        }
        // A rejected resume with no turn and no edits leaves the same repair
        // card free to open a fresh session. A running author is never replaced here.
        if verified.is_some()
            && attempt["resume_only"] != true
            && !fresh
            && !status.success()
            && card["agent"].is_string()
            && session.is_some()
            && this_turn.is_none()
            && slot::unlanded_until(&slot.dir, deadline)?.is_none()
        {
            fresh = true;
            why = None;
            continue;
        }
        let reason = if status.success() {
            if let Some(repair_id) = repair_id
                && finish_repair(git, files, id, repair_id, &slot.dir)?
            {
                return Ok(());
            }
            if repair_id.is_none() && !has_result(&current) {
                let said = last_said(this_turn.as_ref(), &log, log_offset);
                return err("no_result", format!("agent 正常退出但没有写结果：{said}"));
            }
            let Some(reason) = slot::unlanded_until(&slot.dir, deadline)? else {
                if let Some(repair_id) = repair_id {
                    if repair::start(git, repair_id)?.is_some() {
                        return err("repair_unfinished", "复验发现主干仍有原来的失败");
                    }
                    repair::clear(files, &slot.dir)?;
                    return Ok(());
                }
                return Ok(());
            };
            reason
        } else {
            format!(
                "{} {status}：{}",
                text(card, "to"),
                last_said(this_turn.as_ref(), &log, log_offset)
            )
        };
        // 连会话都没有，多半是程序或模型写错了，再试也一样。
        let known = status.success() || session.is_some() || this_turn.is_some();
        let Some(pause) = pauses.next().filter(|_| known) else {
            return err("agent", format!("{reason}。完整输出在 {}", log.display()));
        };
        quota.retries += 1;
        writeln!(files.open_log(id)?, "任务卡 {id}：{reason}，接着做")?;
        if !status.success() {
            let pause = pause
                .trim()
                .parse()
                .map_err(|_| Error::new("config", "aigit-dispatch.retry 要是逗号隔开的秒数"))?;
            *attempt = center::command_json(
                cwd,
                &[
                    "card",
                    "retry",
                    id,
                    "--expect",
                    text(attempt, "dispatch_revision"),
                ],
            )?["card"]
                .clone();
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(pause) {
                check_stop(files, id)?;
                repair::check_deadline(deadline)?;
                thread::sleep(POLL);
            }
            let waiting = show(cwd, id)?;
            if waiting["wanted"] != true
                || waiting["dispatch_revision"] != attempt["dispatch_revision"]
            {
                return err("rescheduled", "等待期间任务卡已经重新安排");
            }
        }
        fresh = false;
        why = Some(reason);
    }
}

#[allow(clippy::too_many_arguments)]
fn launch(
    git: &Git,
    files: &Files,
    running: &FileLock,
    card: &Value,
    dir: &Path,
    why: Option<&str>,
    session: Option<&str>,
    verified: Option<&repair::Start>,
) -> Result<ExitStatus> {
    let id = text(card, "id");
    let handoff = verified.and_then(|start| start.handoff.as_ref());
    let prompt = match (session, why, handoff) {
        (_, _, Some(handoff)) => prompt(card, Some(&handoff.text)),
        (_, None, None) => prompt(card, None),
        (Some(_), Some(why), None) if card["include_updated_plan"] != true => follow_up(id, why),
        // 认不出会话就另开一个，把活和进展都交代清楚。
        (_, Some(why), None) => format!("{}\n\n{}", prompt(card, None), follow_up(id, why)),
    };
    let deadline = verified.map(|start| start.deadline);
    repair::check_deadline(deadline)?;
    let mut agent = aigit::command(dir);
    // 一起复查的卡可以并行续做，但每个宿主的输出仍写回自己的日志。
    let log = files.open_log(id)?;
    agent
        .stdout(log.try_clone()?)
        .stderr(log)
        .args(["agent", "start", text(card, "to")])
        .args(["--unattended", "--prompt", &prompt])
        // 发卡的可能是另一个会话，它的身份不能带给干活的。
        .env_remove("AIGIT_AGENT")
        .env("AIGIT_CARD_ID", id)
        .env("AIGIT_CARD_EXECUTION", text(card, "execution"))
        .env("PATH", aigit_plugin_kit::card::search_path(git)?)
        .stdin(stdin(running)?);
    if let Some(model) = card["model"]
        .as_str()
        .or(verified.and_then(|r| r.model.as_deref()))
    {
        agent.args(["--model", model]);
    }
    if let Some(effort) = card["effort"]
        .as_str()
        .or(verified.and_then(|r| r.effort.as_deref()))
    {
        agent.args(["--effort", effort]);
    }
    if let Some(speed) = card["speed"].as_str() {
        agent.args(["--speed", speed]);
    }
    if let Some(session) = session {
        agent.args(["--resume", session]);
    }
    wait(files, id, ProcessGroupChild::spawn(&mut agent)?, deadline)
}

/// 把这张卡的锁交给 agent 的进程一起拿着：派工进程先没了，锁也要等 agent 退出才放开，
/// 不会有两个程序接着做同一个会话。Windows 的锁不随句柄走，做不到这一点。
fn stdin(running: &FileLock) -> Result<Stdio> {
    Ok(if cfg!(unix) {
        running.file().try_clone()?.into()
    } else {
        Stdio::null()
    })
}

/// 这张卡最近用的会话。从请求记录里按目录找，四家都有。
fn session(cwd: &Path, id: &str) -> Result<Option<String>> {
    let card = show(cwd, id)?;
    if card["agent"].is_string() {
        return Ok(text(&card, "agent")
            .split_once('/')
            .map(|(_, session)| session.to_owned()));
    }
    turn(cwd, &card)
}

fn turn(cwd: &Path, card: &Value) -> Result<Option<String>> {
    Ok(
        latest_turn(cwd, card, card["start"].as_i64().unwrap_or_default(), None)?
            .and_then(|t| t["session"].as_str().map(str::to_owned)),
    )
}

fn latest_turn(
    cwd: &Path,
    card: &Value,
    since: i64,
    session: Option<&str>,
) -> Result<Option<Value>> {
    let at = since.to_string();
    let mut args = vec!["agent", "turns", "--since", &at, "--dir", text(card, "dir")];
    // 同一目录可有别的宿主。只有锁定会话后才可以只取最后一条。
    let agent = session.map(|session| format!("{}/{session}", text(card, "to")));
    if let Some(agent) = &agent {
        args.extend(["--agent", agent.as_str(), "--last", "1"]);
    }
    let turns = center::command_json(cwd, &args)?;
    // --since 也会返回此前开始、到本轮才结束的请求，仍然要核对开始时间。
    Ok(turns["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|t| {
            t["dir"] == card["dir"]
                && t["agent"] == card["to"]
                && t["start"].as_i64() >= Some(since)
                && session.is_none_or(|s| t["session"] == s)
        })
        .cloned())
}

fn text<'a>(card: &'a Value, key: &str) -> &'a str {
    card[key].as_str().unwrap_or_default()
}

fn follow_up(id: &str, why: &str) -> String {
    format!(
        "任务卡 {id} 还没完：{why}。\n接着做完，不要停下来提问。做不下去就运行 `aigit card stop {id} --blocked \"<原因>\"`。做完才运行 `aigit card done {id} --result \"<一句结果>\"`。"
    )
}

fn launch_error(card: &Value, code: &str) -> Error {
    let reason = match code {
        "service_tier_not_allowed" => "宿主拒绝快速模式",
        "fast_request_forbidden" => "快速请求被拒绝（HTTP 403，具体原因未知）",
        _ => return Error::new("launch_blocked", format!("宿主拒绝启动：{code}")),
    };
    let has_session = text(card, "agent")
        .split_once('/')
        .is_some_and(|(_, session)| !session.is_empty());
    let message = if has_session {
        let id = text(card, "id");
        format!("{reason}，请运行 aigit card continue {id} --speed standard")
    } else {
        format!("{reason}。尚未取得会话号，任务已暂停")
    };
    Error::new("launch_blocked", message)
}

fn has_result(card: &Value) -> bool {
    card["execution"].is_string() && card["result"].is_string() && card["result_from"].is_null()
}

fn last_said(turn: Option<&Value>, log: &Path, offset: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let reply = turn.and_then(|turn| turn["reply"].as_str());
    if let Some(line) = reply.and_then(last_nonempty_line) {
        return line.into();
    }
    let mut bytes = Vec::new();
    if let Ok(mut file) = fs::File::open(log)
        && file.seek(SeekFrom::Start(offset)).is_ok()
    {
        let _ = file.read_to_end(&mut bytes);
    }
    last_nonempty_line(&String::from_utf8_lossy(&bytes))
        .unwrap_or("没有输出")
        .into()
}

fn last_nonempty_line(text: &str) -> Option<&str> {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
}

fn prompt(card: &Value, goal: Option<&str>) -> String {
    let mut text = format!(
        "你在做任务卡 {}。没有人在旁边看着，不要停下来提问，拿不准的自己定，写进结果里。\n\n目标：{}\n",
        card["id"].as_str().unwrap_or_default(),
        goal.or_else(|| card["goal"].as_str()).unwrap_or_default(),
    );
    if let Some(reason) = card["watch"]["reason"].as_str() {
        text.push_str(&format!("触发原因：{reason}\n"));
    }
    for (key, title) in [("done_when", "怎样算做完"), ("plan", "打算怎么做")] {
        if let Some(value) = card[key].as_str() {
            text.push_str(&format!("{title}：{value}\n"));
        }
    }
    for (key, title) in [
        ("bounds", "边界，不能越过"),
        ("files", "预计改的文件"),
        ("alters", "会改变的约定"),
        ("tests", "预期会变的测试"),
    ] {
        let items = card[key].as_array().into_iter().flatten();
        let items = items.filter_map(Value::as_str).collect::<Vec<_>>();
        if !items.is_empty() {
            text.push_str(&format!("{title}：\n- {}\n", items.join("\n- ")));
        }
    }
    if let Some(history) = card["handoff"]["history"]
        .as_array()
        .filter(|h| !h.is_empty())
    {
        text.push_str(&format!(
            "上一台机器交接的工作记录（改动已接入当前目录）\n{}\n",
            serde_json::to_string(history).unwrap_or_default()
        ));
    }
    if let Some(say) = card["order"]["say"].as_str() {
        text.push_str(&format!("后来补充：{say}\n"));
    }
    if let Some(from) = card["follows"].as_str() {
        text.push_str(&format!(
            "接着任务卡 {from} 做，先用 `aigit card show {from}` 看它。\n"
        ));
    }
    let id = card["id"].as_str().unwrap_or_default();
    // 写明卡号：宿主报不出会话号时，`done` 也认得是哪张。
    text.push_str(&format!(
        "\n这张卡已经是你当前的任务卡，不用另写。做不下去就运行 `aigit card stop {id} --blocked \"<原因>\"`。中途要等另一张卡就运行 `aigit card edit {id} --after <卡号>` 后退出。做完才运行 `aigit card done {} --result \"<一句结果>\"`，走不通的路用 `--lesson` 写上，没做完或没验证的用 `--left` 写上。",
        card["id"].as_str().unwrap_or_default(),
    ));
    text
}
