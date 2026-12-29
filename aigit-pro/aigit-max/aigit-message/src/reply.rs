//! 回复收到的消息，地址只从原消息里取。

use crate::{SendArgs, store};
use aigit_max_kit::{Message, split_address};
use aigit_plugin_kit::{Result, err, git::Git};

#[derive(clap::Args)]
pub struct Args {
    /// 要回复的消息号，见收到的消息开头。
    id: String,
    /// 回复正文。
    body: String,
    /// 等待本机执行同步。
    #[arg(long)]
    wait: bool,
}

/// 发件会话的完整地址（类型/会话号）。只记了机器或类型的消息没有会话可回。
pub fn address(message: &Message) -> Option<&str> {
    message
        .from_agent
        .as_deref()
        .filter(|agent| split_address(agent).1.is_some_and(|id| !id.is_empty()))
}

pub fn prepare(git: &Git, local_machine: &str, args: &Args) -> Result<SendArgs> {
    let state = store::read(git)?;
    let Some(message) = state.messages.get(&args.id) else {
        return err("message_not_found", format!("本机没有消息 {}", args.id));
    };
    if message.to_machine != local_machine {
        return err(
            "not_received",
            format!("消息 {} 不是发给这台机器的，不能在这里回复", args.id),
        );
    }
    let Some(agent) = address(message) else {
        return err(
            "no_reply_address",
            format!(
                "消息 {} 没有写明发件会话。要新开会话告诉对方，请用 aigit message send {}",
                args.id, message.from_machine
            ),
        );
    };
    Ok(SendArgs {
        to_machine: message.from_machine.clone(),
        body: args.body.clone(),
        to_agent: Some(agent.to_owned()),
        to_session: None,
        from_agent: None,
        paths: Vec::new(),
        todo: false,
        wait: args.wait,
    })
}
