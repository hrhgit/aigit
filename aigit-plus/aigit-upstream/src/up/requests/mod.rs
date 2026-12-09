//! 排队请求（落地、撤回、退回主干）的无状态对账模块。
//!
//! 客户端不再维护影子请求表（`requests`/`superseded`），每轮同步只比对本机活跃队列与
//! 服务器活跃队列，按确定请求号 `up/<机器号>/<本机条目号>/<种类>/<目标>` 补齐取消、发送与收尾。

pub mod id;
pub mod outcome;
mod reconcile;

pub use id::{
    LocalAsk, ReqKind, cancel_late_alarm_key, kind_from_request_id, parse_land_request_id,
    parse_request_id,
};
pub use reconcile::{LocalQueue, read_local_queue, reconcile_requests};

use super::report_error;
use crate::Result;
use crate::link::{Link, answer};
use crate::machine::Machine;
use serde_json::{Value, json};

/// 先在 `state.db:denials` 记下服务器已取消，再经本机长连接发 `op:"cancel"`；
/// `pre-land(stage="cancel")` 核对本机条目并命中 `denial_for` 后直接放行，
/// 不拿 `pass.lock`、不连服务器、不另起一次 `aigit request` 进程。
pub(crate) fn cancel_local_entry(m: &Machine, entry: i64, rid: &str) -> Result<bool> {
    m.state.set_canceled_denial(rid)?;
    let said = m.local_raw(&json!({"op": "cancel", "entry": entry}));
    let state = said["state"].as_str().unwrap_or("");
    Ok(said["ok"] == true || matches!(state, "canceled" | "landed" | "rejected" | "noop"))
}

/// 通过 `op:"retry"` 让本机 `waiting` 条目重新入队；`denials` 交接拒绝原因时先落盘再 `retry`。
pub(crate) fn deny_and_retry_local(
    m: &Machine,
    ask: &LocalAsk,
    rid: &str,
    reason: &str,
) -> Result<bool> {
    m.state.set_denial(rid, reason)?;
    let said = m.local_raw(&json!({"op": "retry", "entry": ask.entry}));
    if said["ok"] != true {
        return Ok(false);
    }
    Ok(said["retried"] == true
        || matches!(
            said["state"].as_str(),
            Some("queued" | "asking" | "landed" | "canceled" | "rejected" | "noop")
        ))
}

/// 服务器上的 `show`；服务器上还没有这个改动时是 `None`。
pub(super) fn show_on_server(link: &mut dyn Link, change: &str) -> Result<Option<Value>> {
    let said = link.call(json!({"op": "show", "id": change}))?;
    match answer(&said) {
        Ok(_) => Ok(Some(said)),
        Err((code, _)) if code == "not_found" => Ok(None),
        Err(_) => report_error(&said),
    }
}
