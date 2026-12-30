//! Explicit session delivery from the command line.

use crate::contract::CONTRACT_VERSION;
use crate::extension::{Delivery, SessionMessage};
use aigit_plugin_kit::{card, git::Git};
use serde_json::{Value, json};

pub(super) fn command(name: &str, args: &[String], leading_json: bool) -> i32 {
    let delivery = if name == "steer" {
        Delivery::Steer
    } else {
        Delivery::Queue
    };
    let mut json_mode = leading_json;
    let Some(request) = parse(delivery, args, &mut json_mode) else {
        let usage = crate::usage::text(Some(name));
        if json_mode || args.iter().any(|arg| arg == "--json") {
            super::print_json(&json!({"ok":false,"error":"usage","message":usage}));
        } else {
            eprintln!("{usage}");
        }
        return 2;
    };
    let reply = match dispatch(&request, delivery) {
        Ok(Some(answer)) => answer,
        Ok(None) => request.send(delivery),
        Err(error) => error.to_json(),
    };
    super::finish(&reply, json_mode, |reply| match delivery {
        Delivery::Queue => "消息已排入会话，下一轮处理".to_owned(),
        Delivery::Steer if reply["dispatched"] == true => format!(
            "任务卡 {} 已停下原步骤，派工已接下原会话的续做请求",
            reply["card"].as_str().unwrap_or_default()
        ),
        Delivery::Steer => format!(
            "已停下原回合，消息已送入同一会话的新回合 {}",
            reply["turn"].as_str().unwrap_or_default()
        ),
    })
}

// --turn 指定的是宿主回合号，只有宿主自己能核实。
fn dispatch(
    request: &SessionMessage,
    delivery: Delivery,
) -> aigit_plugin_kit::Result<Option<Value>> {
    if delivery != Delivery::Steer || request.turn.is_some() {
        return Ok(None);
    }
    let cwd = std::env::current_dir()?;
    let Ok(git) = Git::discover(&cwd, false) else {
        return Ok(None);
    };
    if !card::dispatch_enabled(&git)? {
        return Ok(None);
    }
    let address = format!("{}/{}", request.id, request.session);
    card::steer(&cwd, &address, None, &request.text)
}

fn parse(delivery: Delivery, args: &[String], json_mode: &mut bool) -> Option<SessionMessage> {
    let mut id = None;
    let mut session = None;
    let mut turn = None;
    let mut text = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" => *json_mode = true,
            "--text" if text.is_none() => text = Some(args.next()?),
            "--turn" if delivery == Delivery::Steer && turn.is_none() => {
                let value = args.next()?;
                if value.starts_with('-') {
                    return None;
                }
                turn = Some(value.to_owned());
            }
            _ if arg.starts_with('-') => return None,
            _ if id.is_none() => id = Some(arg),
            _ if session.is_none() => session = Some(arg),
            _ => return None,
        }
    }
    Some(SessionMessage {
        version: CONTRACT_VERSION,
        id: id?.to_owned(),
        session: session?.to_owned(),
        text: text?.to_owned(),
        turn,
    })
}
