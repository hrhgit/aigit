//! 做一张卡：认领、启动 agent、等它退出、收场。

use crate::{Files, slot};
use aigit_plugin_kit::{Error, Result, aigit, center, err, fsutil, git::Git};
use serde_json::Value;
use std::{env, ffi::OsString, fs, path::Path, process::Stdio};

pub fn card(git: &Git, cwd: &Path, files: &Files, id: &str) -> Result<()> {
    fs::create_dir_all(&files.0)?;
    let Some(_running) = fsutil::try_lock_exclusive(&files.card(id))? else {
        return Ok(());
    };
    let card = center::command_json(cwd, &["card", "show", id, "--json"])?["card"].clone();
    if card["state"] != "queued" {
        return Ok(());
    }
    let error = work(git, cwd, files, id, &card).err();
    let mut args = vec!["card", "end", id, "--json"];
    if let Some(error) = &error {
        eprintln!("任务卡 {id}：{error}");
        args.extend(["--error", &error.message]);
    }
    center::command_json(cwd, &args)?;
    Ok(())
}

fn work(git: &Git, cwd: &Path, files: &Files, id: &str, card: &Value) -> Result<()> {
    let slot = slot::take(git, cwd, files)?;
    let (dir, log) = (slot.dir.to_string_lossy(), files.log(id));
    let log = log.to_string_lossy();
    center::command_json(
        cwd,
        &["card", "start", id, "--dir", &dir, "--log", &log, "--json"],
    )?;
    let field = |key: &str| card[key].as_str().unwrap_or_default();
    let mut agent = aigit::command(&slot.dir);
    agent
        .args(["agent", "start", field("to")])
        .args(["--model", field("model"), "--effort", field("effort")])
        .args(["--unattended", "--prompt", &prompt(card)])
        // 发卡的可能是另一个会话，它的身份不能带给干活的。
        .env_remove("AIGIT_AGENT")
        .env("PATH", search_path(git)?)
        .stdin(Stdio::null());
    let status = agent.status()?;
    if !status.success() {
        return err(
            "agent",
            format!(
                "{} {status}：{}。完整输出在 {log}",
                field("to"),
                last_line(&log)
            ),
        );
    }
    Ok(())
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
fn last_line(log: &str) -> String {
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
