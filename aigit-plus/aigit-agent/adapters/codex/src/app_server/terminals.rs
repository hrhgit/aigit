//! Codex may keep a long-running command alive after turn/interrupt.
//! Its terminal list is thread-wide, so match item IDs to the interrupted turn.
use super::{RpcError, rpc};
use crate::ended;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::Path;
use tungstenite::WebSocket;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Terminal {
    item_id: String,
    process_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    data: Vec<Terminal>,
    next_cursor: Option<String>,
}

pub(super) fn stop(
    socket: &mut WebSocket<impl Read + Write>,
    session: &str,
    turn: &str,
) -> Result<(), RpcError> {
    let mut params = json!({"threadId":session});
    let mut terminals = Vec::new();
    let mut id = 6;
    loop {
        let reply = rpc(
            socket,
            id,
            "thread/backgroundTerminals/list",
            params.clone(),
        )?;
        let page: Page = serde_json::from_value(reply)
            .map_err(|e| RpcError::Rejected(format!("Codex 终端列表无效：{e}")))?;
        terminals.extend(page.data);
        id += 1;
        let Some(cursor) = page.next_cursor else {
            break;
        };
        params["cursor"] = json!(cursor);
    }
    if terminals.is_empty() {
        return Ok(());
    }
    // Running commands need not appear in thread/turns/list. The rollout has
    // their call ids from the moment Codex issues the calls.
    let info = rpc(
        socket,
        id,
        "thread/read",
        json!({"threadId":session,"includeTurns":false}),
    )?;
    let path = info["thread"]["path"]
        .as_str()
        .filter(|_| info["thread"]["id"] == session)
        .ok_or_else(|| RpcError::Rejected("Codex 未提供原会话记录路径".into()))?;
    let calls = turn_calls(Path::new(path), turn)?;
    for terminal in terminals {
        if calls.contains(&terminal.item_id) {
            id += 1;
            let target = json!({"threadId":session,"processId":terminal.process_id});
            let reply = rpc(socket, id, "thread/backgroundTerminals/terminate", target)?;
            if reply["terminated"] != true {
                return Err(RpcError::Rejected("Codex 未确认命令已停止".into()));
            }
        }
    }
    Ok(())
}

fn turn_calls(path: &Path, turn: &str) -> Result<BTreeSet<String>, RpcError> {
    let mut calls = BTreeSet::new();
    let mut found = false;
    ended::lines_from_end(path, |line| {
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        let payload = &row["payload"];
        if row["type"] == "event_msg" && payload["type"] == "task_started" {
            found = payload["turn_id"] == turn;
            return false;
        }
        if row["type"] == "response_item"
            && payload["type"] == "function_call"
            && let Some(call) = payload["call_id"].as_str()
        {
            calls.insert(call.to_owned());
        }
        true
    })
    .map_err(|e| RpcError::Rejected(format!("读取 Codex 会话记录失败：{e}")))?;
    if !found {
        return Err(RpcError::Rejected("无法核对命令所属的回合".into()));
    }
    Ok(calls)
}
