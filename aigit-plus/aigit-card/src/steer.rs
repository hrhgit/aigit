//! 派工管理的会话只有原派工程序能停。沿用停卡和续做的指令、目录和会话。
use crate::{
    assign,
    card::{self, Card},
    handoff,
    state::Pause,
};
use aigit_plugin_kit::{Result, err, fsutil, git::Git};
use serde_json::{Value, json};
use std::path::Path;

pub fn receipt(key: &str) -> String {
    format!("steer:{key}")
}

pub fn interrupt(
    git: &Git,
    work: &Path,
    observed: &Card,
    agent: &str,
    text: &str,
    key: Option<&str>,
) -> Result<Value> {
    if text.trim().is_empty() {
        return err("usage", "插话内容不能为空");
    }
    if !observed.active() || observed.moving.is_some() {
        return err("no_active_turn", "这张卡当前没有可插话的执行轮次");
    }
    if !aigit_plugin_kit::card::dispatch_enabled(git)? {
        return err("steer_unsupported", "本机没有启用派工，无法停下这个会话");
    }
    let root = git.data_dir.join("card");
    let id = &observed.id;
    let path = root.join(format!("{id}.json"));
    let write_lock = root.join("write.lock");
    let paused = {
        let _lock = fsutil::lock_exclusive(&write_lock)?;
        let mut current = card::read(&path)?;
        current.expect_dispatch(&observed.dispatch_revision())?;
        current.expect_executor(observed.execution.as_deref(), &observed.dir, Some(agent))?;
        current.agent = Some(agent.to_owned());
        current.pause(Pause::Stopped, None);
        current.report_pending = false;
        current.save(&root)?;
        current.dispatch_revision()
    };
    // 派工程序收场也要写卡。释放写锁后等原进程组退出，再核对暂停指令。
    require_dispatch(assign::send_ready(git, work, &[], &[id])?)?;
    if handoff::running(git, observed)? {
        return err("still_running", format!("任务卡 {id} 尚未停下，消息未发送"));
    }
    let answer = json!({"ok":true,"card":id,"dispatched":true,"interrupted":observed.execution});
    {
        let _lock = fsutil::lock_exclusive(&write_lock)?;
        let mut current = card::read(&path)?;
        current.expect_dispatch(&paused)?;
        current.resume_only = true;
        current.resume(Some(text.to_owned()));
        if let Some(key) = key {
            current.relay_results.insert(receipt(key), answer.clone());
        }
        current.save(&root)?;
    }
    require_dispatch(assign::send_ready(git, work, &[id], &[])?)?;
    Ok(answer)
}

fn require_dispatch(replies: Vec<Value>) -> Result<()> {
    let Some(reply) = replies.iter().find(|r| r["name"] == "dispatch") else {
        return err("no_dispatcher", "派工程序没有接下插话请求");
    };
    if reply["ok"] != true {
        return err(
            reply["error"].as_str().unwrap_or("dispatch").to_owned(),
            reply["message"]
                .as_str()
                .unwrap_or("派工程序没有确认操作")
                .to_owned(),
        );
    }
    Ok(())
}
