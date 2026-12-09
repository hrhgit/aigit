//! 线协议与会话兼容分支（删除条件均标注在各项注释里）。

use crate::Result;
use crate::link::{Link, LinkResult};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不认识 `op: "info"` 的旧服务器时删除）。
/// `install` 探针发 `op: "info"` 收到 `usage` 时，退回旧版空机器 `hello`。
pub fn probe_server_legacy_hello(link: &mut dyn Link) -> LinkResult<Value> {
    link.call(json!({
        "op": "hello",
        "machine": "",
        "since": Value::Null,
        "site": "",
        "daemon": false,
    }))
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有发空 `machine` `hello` 探针的旧客户端时删除）。
/// 服务器收到 `machine == ""` 的 `hello` 时不建会话、不登记，直接当只读 `info` 回答。
pub fn is_legacy_empty_machine_hello(req: &Value) -> bool {
    req.get("machine").and_then(Value::as_str) == Some("")
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有 `PROTOCOL = 1` 服务器均已升级到不再在
/// `sync_client_apart_alarm` 里读 `local_main` 的版本时删除；`74c77e9d7` 之前的 `PROTOCOL = 1`
/// 服务器仍在清空 `apart:<machine>` 时拿 `local_main` 判祖先）。
/// 尚未确认服务器支持 `info`（或已知不支持）时，复用已读到的 `local_main` 随 `hello` 附带。
pub fn attach_legacy_local_main_on_hello(
    req: &mut Value,
    local_main: Option<&Value>,
    server_supports_info: Option<bool>,
) {
    if server_supports_info == Some(true) {
        return;
    }
    if let Some(lm) = local_main
        && !lm.is_null()
        && let Some(obj) = req.as_object_mut()
    {
        obj.insert("local_main".into(), lm.clone());
    }
}

/// 同 [`attach_legacy_local_main_on_hello`]（删除条件同上）：仅在旧服务器（`hello.ops`
/// 不含 `info`）上发 `client_alarms` 时补读并附带 `local_main`；新服务器零 `git rev-parse`。
pub fn attach_legacy_local_main_on_client_alarms(
    req: &mut Value,
    run: &crate::run::Runner,
    server_supports_info: bool,
) -> Result<()> {
    if server_supports_info {
        return Ok(());
    }
    let local_main = run.rev(MAIN_REF)?;
    if let Some(obj) = req.as_object_mut() {
        obj.insert("local_main".into(), json!(local_main));
    }
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有客户端都在 `hello` 中带非空 `instance`
/// 且所有 `server.db` 均有 `sessions.instance_id` 列时删除）。
/// 旧客户端不带 `instance` 且库里尚无该机 `sessions` 行（或旧库缺 `instance_id` 列）时沿用原放行判定；
/// 若库里已有行且 `instance_id` 为空串（`Some("")`），不再当成同一主人放行。
pub fn allow_legacy_empty_session_instance(holder: Option<&str>, req_instance: &str) -> bool {
    holder.is_none() && req_instance.is_empty()
}
