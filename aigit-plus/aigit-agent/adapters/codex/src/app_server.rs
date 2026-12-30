//! Interrupt the active turn, then start a new turn on the same Codex thread.

use aigit_host_kit::contract::{SteerOutcome, WakeCall};
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use tungstenite::{Message, WebSocket};

mod terminals;
#[cfg(test)]
mod tests;

pub(super) fn control_socket(home: &Path) -> PathBuf {
    home.join("app-server-control")
        .join("app-server-control.sock")
}

pub(super) fn steer(call: &WakeCall<'_>, expected: Option<&str>) -> SteerOutcome {
    if !aigit_host_kit::launch::is_session_uuid(call.session) {
        return SteerOutcome::failed("invalid_session", "需要 Codex 会话的完整 UUID");
    }
    if let Some(endpoint) = std::env::var_os("AIGIT_CODEX_APP_SERVER") {
        let endpoint = endpoint.to_string_lossy();
        let address = endpoint
            .strip_prefix("ws://")
            .and_then(|s| s.trim_end_matches('/').parse::<SocketAddr>().ok())
            .filter(|address| address.ip().is_loopback());
        let Some(address) = address else {
            return SteerOutcome::failed(
                "config",
                "AIGIT_CODEX_APP_SERVER 需要本机地址，如 ws://127.0.0.1:4500",
            );
        };
        return match TcpStream::connect(address) {
            Ok(stream) => steer_over(stream, &endpoint, call, expected),
            Err(error) => unavailable(error),
        };
    }
    let home = match super::history::resolve_home() {
        Ok(home) => home,
        Err(reason) => return unavailable(reason),
    };
    match platform::open_local_socket(&control_socket(&home)) {
        Ok(stream) => steer_over(stream, "ws://localhost/", call, expected),
        Err(error) => unavailable(error),
    }
}

fn unavailable(error: impl std::fmt::Display) -> SteerOutcome {
    SteerOutcome::failed(
        "server_unavailable",
        format!(
            "无法连接管理该会话的 Codex app-server，请检查本机控制连接或 AIGIT_CODEX_APP_SERVER。{error}"
        ),
    )
}

fn steer_over(
    stream: impl Read + Write,
    url: &str,
    call: &WakeCall<'_>,
    expected: Option<&str>,
) -> SteerOutcome {
    let (mut socket, _) = match tungstenite::client(url, stream) {
        Ok(connection) => connection,
        Err(error) => return unavailable(error),
    };
    let turn = match active_turn(&mut socket, call.session) {
        Ok(turn) => turn,
        Err(outcome) => return outcome,
    };
    if expected.is_some_and(|id| id != turn) {
        return SteerOutcome::failed("turn_changed", "当前回合与指定的回合号不符");
    }
    let stop = json!({"threadId":call.session, "turnId":turn});
    if let Err(error) = rpc(&mut socket, 3, "turn/interrupt", stop) {
        return SteerOutcome::failed(
            "interrupt_failed",
            format!("无法确认 Codex 已停下，消息未发送：{error}"),
        );
    }
    let stopped = match latest_turn(&mut socket, 4, call.session) {
        Ok(value) => value,
        Err(error) => {
            return SteerOutcome::failed(
                "interrupt_failed",
                format!("无法核对 Codex 是否停下，消息未发送：{error}"),
            );
        }
    };
    if stopped["id"] != turn || stopped["status"] != "interrupted" {
        return SteerOutcome::failed("interrupt_failed", "Codex 未确认指定回合已中断，消息未发送");
    }
    if let Err(error) = terminals::stop(&mut socket, call.session, &turn) {
        return SteerOutcome::failed(
            "interrupt_failed",
            format!("旧回合已中断，无法确认本轮命令已停下，消息未发送：{error}"),
        );
    }
    let params = json!({
        "threadId":call.session,
        "input":[{"type":"text","text":call.text}]
    });
    match rpc(&mut socket, 5, "turn/start", params) {
        Ok(result) => match result["turn"]["id"].as_str() {
            Some(id)
                if !id.trim().is_empty()
                    && id != turn
                    && result["turn"]["status"] == "inProgress" =>
            {
                SteerOutcome::Delivered {
                    interrupted: turn,
                    turn: id.to_owned(),
                }
            }
            _ => SteerOutcome::Uncertain {
                message: "旧回合已停下，Codex 没有确认接收消息的新回合".into(),
                turn: None,
            },
        },
        Err(RpcError::Rejected(why)) => SteerOutcome::failed(
            "start_rejected",
            format!("旧回合已停下，新回合启动失败：{why}"),
        ),
        Err(RpcError::Transport(message)) => SteerOutcome::Uncertain {
            message: format!("旧回合已停下，无法确认新回合是否收到：{message}"),
            turn: None,
        },
    }
}

fn latest_turn(
    socket: &mut WebSocket<impl Read + Write>,
    id: u64,
    session: &str,
) -> Result<Value, RpcError> {
    let params =
        json!({"threadId":session, "limit":1, "sortDirection":"desc", "itemsView":"notLoaded"});
    let result = rpc(socket, id, "thread/turns/list", params)?;
    let data = result["data"]
        .as_array()
        .ok_or_else(|| RpcError::Rejected("Codex 没有返回回合列表".into()))?;
    Ok(data.first().cloned().unwrap_or_default())
}

fn active_turn(
    socket: &mut WebSocket<impl Read + Write>,
    session: &str,
) -> Result<String, SteerOutcome> {
    let init = json!({
        "clientInfo":{"name":"aigit-agent","version":env!("CARGO_PKG_VERSION")},
        "capabilities":{"experimentalApi":true}
    });
    rpc(socket, 1, "initialize", init).map_err(RpcError::before_send)?;
    socket
        .send(Message::text(json!({"method":"initialized"}).to_string()))
        .map_err(unavailable)?;
    let turn = latest_turn(socket, 2, session).map_err(RpcError::before_send)?;
    if turn["status"] != "inProgress" {
        return Err(SteerOutcome::failed(
            "no_active_turn",
            "这个 Codex 会话当前没有正在进行的回合",
        ));
    };
    turn["id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| SteerOutcome::failed("protocol", "Codex 没有返回当前回合号"))
}

enum RpcError {
    Rejected(String),
    Transport(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(why) | Self::Transport(why) => f.write_str(why),
        }
    }
}

impl RpcError {
    fn before_send(self) -> SteerOutcome {
        match self {
            Self::Rejected(why) => SteerOutcome::failed("server_rejected", why),
            Self::Transport(why) => unavailable(why),
        }
    }
}

fn rpc(
    socket: &mut WebSocket<impl Read + Write>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    let request = json!({"id":id, "method":method, "params":params});
    socket
        .send(Message::text(request.to_string()))
        .map_err(|error| RpcError::Transport(format!("发送 Codex {method} 请求失败：{error}")))?;
    loop {
        let frame = socket.read().map_err(|error| {
            RpcError::Transport(format!("读取 Codex {method} 回执失败：{error}"))
        })?;
        let Message::Text(text) = frame else { continue };
        let mut value: Value = serde_json::from_str(&text)
            .map_err(|error| RpcError::Transport(format!("Codex {method} 回执无效：{error}")))?;
        if value["id"] != id || value.get("method").is_some() {
            continue;
        }
        if !value["error"].is_null() {
            let detail = value["error"]["message"]
                .as_str()
                .unwrap_or("Codex 拒绝了请求");
            return Err(RpcError::Rejected(format!("Codex {method} 失败：{detail}")));
        }
        return value
            .get_mut("result")
            .map(Value::take)
            .ok_or_else(|| RpcError::Transport(format!("Codex {method} 没有返回结果")));
    }
}
