//! 做一张卡：认领、启动 agent、等它退出、收场。

use crate::{Files, slot};
use aigit_plugin_kit::{
    Error, Result, aigit, center, err,
    fsutil::{self, FileLock},
    git::Git,
};
use serde_json::Value;
use std::{env, ffi::OsString, fs, path::Path, process::Stdio, thread, time::Duration};

/// 没正常退出时，隔这么多秒再接着做。没落地的马上接着做，也算一次。
const RETRY: &str = "10,60,300";

pub fn card(git: &Git, cwd: &Path, files: &Files, id: &str) -> Result<()> {
    fs::create_dir_all(&files.0)?;
    let Some(running) = fsutil::try_lock_exclusive(&files.card(id))? else {
        return Ok(());
    };
    let card = show(cwd, id)?;
    if card["state"] != "queued" && card["state"] != "open" {
        return Ok(());
    }
    let error = work(git, cwd, files, &running, &card).err();
    if error.as_ref().is_some_and(|e| e.is_code("busy")) {
        // 另一张卡正在用原目录，保留就绪状态，等它收场或下次定时核对。
        return Ok(());
    }
    let mut args = vec!["card", "end", id, "--json"];
    if let Some(error) = &error {
        eprintln!("任务卡 {id}：{error}");
        args.extend(["--error", &error.message]);
    }
    center::command_json(cwd, &args)?;
    Ok(())
}

fn show(cwd: &Path, id: &str) -> Result<Value> {
    Ok(center::command_json(cwd, &["card", "show", id, "--json"])?["card"].clone())
}

/// 一直做到 agent 正常退出、改动都落了地。没到这一步就给同一个会话发后续消息。
fn work(git: &Git, cwd: &Path, files: &Files, running: &FileLock, card: &Value) -> Result<()> {
    let id = text(card, "id");
    let log = files.log(id);
    let mut why = None;
    let slot = if card["state"] == "open" {
        let slot = slot::hold(files, text(card, "dir"))?;
        why = if card["result"].is_null() {
            Some("上一轮没做完就断了，可能是电脑重启或程序被关掉".into())
        } else {
            slot::unlanded(&slot.dir)?
        };
        if why.is_none() {
            return Ok(());
        }
        slot
    } else {
        let slot = if card["message"].is_string() {
            slot::hold(files, text(card, "dir"))?
        } else {
            slot::take(git, cwd, files)?
        };
        let (dir, log) = (slot.dir.to_string_lossy(), log.to_string_lossy());
        center::command_json(
            cwd,
            &["card", "start", id, "--dir", &dir, "--log", &log, "--json"],
        )?;
        slot
    };
    let retry = git.config("aigit-dispatch.retry")?;
    let mut pauses = retry.as_deref().unwrap_or(RETRY).split(',');
    loop {
        let session = session(cwd, id)?;
        let prompt = match (&session, &why) {
            (_, None) => prompt(card),
            (Some(_), Some(why)) => follow_up(id, why),
            // 认不出会话就另开一个，把活和进展都交代清楚。
            (None, Some(why)) => format!("{}\n\n{}", prompt(card), follow_up(id, why)),
        };
        let mut agent = aigit::command(&slot.dir);
        agent
            .args(["agent", "start", text(card, "to")])
            .args(["--model", text(card, "model")])
            .args(["--effort", text(card, "effort")])
            .args(["--unattended", "--prompt", &prompt])
            // 发卡的可能是另一个会话，它的身份不能带给干活的。
            .env_remove("AIGIT_AGENT")
            .env("PATH", search_path(git)?)
            .stdin(stdin(running)?);
        if let Some(session) = &session {
            agent.args(["--resume", session]);
        }
        let status = agent.status()?;
        let reason = if status.success() {
            let Some(reason) = slot::unlanded(&slot.dir)? else {
                return Ok(());
            };
            reason
        } else {
            format!("{} {status}：{}", text(card, "to"), last_line(&log))
        };
        if show(cwd, id)?["state"] != "open" {
            return Ok(());
        }
        // 连会话都没有，多半是程序或模型写错了，再试也一样。
        let known = status.success() || self::session(cwd, id)?.is_some();
        let Some(pause) = pauses.next().filter(|_| known) else {
            return err("agent", format!("{reason}。完整输出在 {}", log.display()));
        };
        eprintln!("任务卡 {id}：{reason}，接着做");
        if !status.success() {
            let pause = pause
                .trim()
                .parse()
                .map_err(|_| Error::new("config", "aigit-dispatch.retry 要是逗号隔开的秒数"))?;
            thread::sleep(Duration::from_secs(pause));
        }
        why = Some(reason);
    }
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
    if card["message"].is_string() {
        return Ok(text(&card, "agent")
            .split_once('/')
            .map(|(_, session)| session.to_owned()));
    }
    let turns = center::command_json(cwd, &["agent", "turns", "--json"])?;
    Ok(turns["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|t| {
            t["dir"] == card["dir"]
                && t["agent"] == card["to"]
                && t["start"].as_i64() >= card["start"].as_i64()
        })
        .and_then(|t| t["session"].as_str().map(str::to_owned)))
}

fn text<'a>(card: &'a Value, key: &str) -> &'a str {
    card[key].as_str().unwrap_or_default()
}

fn follow_up(id: &str, why: &str) -> String {
    format!(
        "任务卡 {id} 还没完：{why}。\n接着做完，不要停下来提问。最后再运行一次 `aigit card done --result \"<一句结果>\"`。"
    )
}

/// 收卡的可能是后台服务，它的 PATH 里往往没有用户装 agent 的目录，补上启用时记下的。
fn search_path(git: &Git) -> Result<OsString> {
    let mut dirs = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    if let Some(saved) = git.config_local(crate::PATH)? {
        for dir in env::split_paths(&saved) {
            if !dirs.contains(&dir) {
                dirs.push(dir)
            }
        }
    }
    env::join_paths(dirs).map_err(|e| Error::new("path", e.to_string()))
}

/// 出错的原因一般在最后一行。
fn last_line(log: &Path) -> String {
    let text = fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let line = text.lines().rev().find(|line| !line.trim().is_empty());
    line.unwrap_or("没有输出")
        .trim()
        .chars()
        .take(300)
        .collect()
}

fn prompt(card: &Value) -> String {
    let mut text = format!(
        "你在做任务卡 {}。没有人在旁边看着，不要停下来提问，拿不准的自己定，写进结果里。\n\n目标：{}\n",
        card["id"].as_str().unwrap_or_default(),
        card["goal"].as_str().unwrap_or_default(),
    );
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
    if let Some(from) = card["follows"].as_str() {
        text.push_str(&format!(
            "接着任务卡 {from} 做，先用 `aigit card show {from}` 看它。\n"
        ));
    }
    text.push_str(
        "\n这张卡已经是你当前的任务卡，不用另写。做完后运行 `aigit card done --result \"<一句结果>\"`，走不通的路用 `--lesson` 写上。",
    );
    text
}
