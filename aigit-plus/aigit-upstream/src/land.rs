//! 落地前与取消前被问（`aigit-upstream pre-land`）：
//!
//! - `stage: "land"`：不连网，记下请求并回答“还要等”+ `ask_cancel: true`（由 `aigit.landHere false`
//!   在内核层保证本机绝不自己推进主干；本程序负责记下请求、拉起服务、持有取消权以及在服务器
//!   拒绝时经 `queue retry` 照抄原因）。
//! - `stage: "cancel"`：未送出（`new`）或服务器已确认终结的立刻放行；已送出或可能在途的先
//!   落盘 `cancel_pending` 再连服务器确认——服务器取消成了放行，已经在落或落了拒绝
//!   （`cancel_refused`，说明要撤回请在服务器上 `aigit revert`），断网连不上时答 `pending`
//!   （`cancel_pending`），联网同步后自动向服务器取消并收尾。

use crate::config::Config;
use crate::identity::SERVER_MACHINE_KEY;
use crate::link::Link;
use crate::local::{Ask, Request, State};
use crate::machine::{Machine, SessionLink, acquire_pass_lock};
use crate::pipe::PipeLink;
use crate::up::{CancelServerOutcome, cancel_request_on_server, late_cancel_reason};
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::aigit::pre_land_answer;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::time::Duration;

/// 落地前/取消前程序的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Pending { reason: String, ask_cancel: bool },
    Deny(String),
}

impl Decision {
    pub fn pending_hold(reason: impl Into<String>) -> Self {
        Self::Pending {
            reason: reason.into(),
            ask_cancel: true,
        }
    }

    pub fn pending(reason: impl Into<String>) -> Self {
        Self::Pending {
            reason: reason.into(),
            ask_cancel: false,
        }
    }

    /// 写到标准输出的那一行（放行时什么也不写）。
    pub fn to_json(&self) -> Option<Value> {
        match self {
            Decision::Allow => None,
            Decision::Pending { reason, ask_cancel } => {
                Some(pre_land_answer("pending", reason, &[], *ask_cancel))
            }
            Decision::Deny(why) => Some(pre_land_answer("deny", why, &[], false)),
        }
    }
}

pub const WAITING: &str = "在服务器上排队（aigit-upstream）";
const CANCEL_WAITING: &str = "正在等待服务器确认取消（aigit-upstream）";
const OFFLINE_CANCEL_PENDING: &str = "现在连不上服务器，已记下取消请求；联网同步后会自动向服务器确认取消，若服务器已落地则以主干为准";
const CANCEL_LINK_TIMEOUT: Duration = Duration::from_secs(15);

/// 回答一次 `pre-land` 询问：按 `stage` 分派给落地（`"land"`）或取消（`"cancel"`）。
pub fn pre_land(git: &Git, input: &Value) -> Result<Decision> {
    match input["stage"].as_str() {
        Some("cancel") => pre_land_cancel(git, input, None),
        _ => pre_land_land(git, input),
    }
}

/// 供模拟测试用可替换连接测试 `stage: "cancel"`。
pub fn pre_land_cancel_with_link(
    git: &Git,
    input: &Value,
    link: &mut dyn Link,
) -> Result<Decision> {
    pre_land_cancel(git, input, Some(link))
}

/// 回答一次落地前的问（普通落地、单次撤回和退回主干走同一套排队转发）。
fn pre_land_land(git: &Git, input: &Value) -> Result<Decision> {
    let config = Config::load(git)?;
    if config.remote.is_none() {
        return Ok(Decision::Allow); // 没有上游：和现在一样只在本机
    }
    let Some(entry) = input["entry"].as_i64() else {
        return crate::err("usage", "落地前的输入里没有 entry");
    };
    let reverts = input["reverts"].as_str().unwrap_or("");
    let rollback_to = input["to"].as_str().unwrap_or("");
    let change = input["change"]["id"].as_str().unwrap_or("");
    let version = input["version"].as_str().unwrap_or("");
    if reverts.is_empty() && rollback_to.is_empty() && (change.is_empty() || version.is_empty()) {
        return crate::err("usage", "落地前的输入里没有 change.id 或 version");
    }
    let who = if input["who"].is_object() {
        input["who"].to_string()
    } else {
        String::new()
    };
    let state = State::open(&git.data_dir)?;
    let r = state.ask(Ask {
        entry,
        change,
        version,
        reverts,
        rollback_to,
        who: &who,
    })?;
    match r.state.as_str() {
        "denied" | "told" => {
            state.move_request(entry, version, "denied", "told", None, &r.reason)?;
            Ok(Decision::Deny(r.reason))
        }
        "noop" => {
            let why = "服务器判定这次落地没有改动（noop），主干随后又有变化；请同步后按需重新请求";
            state.move_request(entry, version, "noop", "told", None, why)?;
            Ok(Decision::Deny(why.to_string()))
        }
        "landed" | "settling" if !rollback_to.is_empty() => {
            let why = "服务器已经完成了这次退回主干（主干随后又有新变化），本机不再重复退回";
            state.move_request(entry, version, &r.state, "told", None, why)?;
            Ok(Decision::Deny(why.to_string()))
        }
        "landed" => {
            let why = "服务器已落地但随后被撤回或退回，请同步后按需重新请求";
            state.move_request(entry, version, "landed", "told", None, why)?;
            Ok(Decision::Deny(why.to_string()))
        }
        "canceled" => {
            // 仅在 `stage="cancel"` 返回放行后、内核提交取消前极短窗口进程被杀时可能出现。
            let why = "这个请求已在服务器上取消，不再落地";
            state.move_request(entry, version, "canceled", "told", None, why)?;
            Ok(Decision::Deny(why.to_string()))
        }
        "cancel_pending" => Ok(Decision::pending_hold(CANCEL_WAITING)),
        _ => Ok(Decision::pending_hold(WAITING)),
    }
}

fn target_matches_cancel_input(
    r: &Request,
    change: &str,
    version: &str,
    reverts: &str,
    rollback_to: &str,
) -> bool {
    r.change == change
        && r.version == version
        && r.reverts == reverts
        && r.rollback_to == rollback_to
}

/// 已经在本机状态机里明确可放行或必拒绝的状态，直接得出结论，不占 `pass.lock`、不连网。
fn fast_cancel_decision(state: &State, r: &Request) -> Result<Option<Decision>> {
    match r.state.as_str() {
        "new" => {
            if state.move_request(r.entry, &r.version, "new", "canceled", None, "本机取消了")?
            {
                Ok(Some(Decision::Allow))
            } else {
                Ok(None)
            }
        }
        "canceling" | "canceled" | "denied" | "told" | "noop" => Ok(Some(Decision::Allow)),
        "settling" | "landed" => Ok(Some(Decision::Deny(late_cancel_reason(r, r.server_entry)))),
        _ => Ok(None),
    }
}

/// 回答一次 `stage: "cancel"` 询问。
fn pre_land_cancel(
    git: &Git,
    input: &Value,
    custom_link: Option<&mut dyn Link>,
) -> Result<Decision> {
    let config = Config::load(git)?;
    if config.remote.is_none() {
        return Ok(Decision::Allow);
    }
    let Some(entry) = input["entry"].as_i64() else {
        return crate::err("usage", "取消前的输入里没有 entry");
    };
    let change = input["change"]
        .as_str()
        .or_else(|| input["change"]["id"].as_str())
        .unwrap_or("");
    let version = input["version"].as_str().unwrap_or("");
    let reverts = input["reverts"].as_str().unwrap_or("");
    let rollback_to = input["to"].as_str().unwrap_or("");

    let state = State::open(&git.data_dir)?;
    let existing = state
        .request(entry)?
        .filter(|r| target_matches_cancel_input(r, change, version, reverts, rollback_to));
    if let Some(r) = &existing
        && let Some(dec) = fast_cancel_decision(&state, r)?
    {
        return Ok(dec);
    }
    if existing.is_none() {
        // state.db 丢过或缺少该行：保守按可能已送出（sending）记回，再查服务器确认。
        state.recover_request(Ask {
            entry,
            change,
            version,
            reverts,
            rollback_to,
            who: "",
        })?;
    }
    // 连网前先把 `cancel_pending` 落盘（synchronous=FULL）：中途被杀时下次同步照样收尾。
    let Some(r) = state.mark_cancel_pending(entry, version)? else {
        return Ok(Decision::Allow);
    };
    if let Some(dec) = fast_cancel_decision(&state, &r)? {
        return Ok(dec);
    }

    let _lock = acquire_pass_lock(&git.data_dir)?;
    let Some(r) = state.request(entry)? else {
        return Ok(Decision::Allow);
    };
    if let Some(dec) = fast_cancel_decision(&state, &r)? {
        return Ok(dec);
    }
    let machine = Machine::from_git(git.clone())?;
    let outcome = match custom_link {
        Some(link) => confirm_cancel_on_link(&machine, link, &r),
        None => {
            let mut pipe = match PipeLink::connect(git, &config) {
                Ok(mut l) => {
                    l.timeout = CANCEL_LINK_TIMEOUT;
                    l
                }
                Err(_) => return Ok(Decision::pending(OFFLINE_CANCEL_PENDING)),
            };
            confirm_cancel_on_link(&machine, &mut pipe, &r)
        }
    };
    match outcome {
        Ok(CancelServerOutcome::Canceled {
            server_entry,
            note_superseded,
        }) => {
            if note_superseded {
                state.note_superseded(
                    r.entry,
                    &r.change,
                    &r.version,
                    &r.reverts,
                    &r.rollback_to,
                    None,
                )?;
            }
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                "canceled",
                server_entry,
                "本机取消了",
            )?;
            Ok(Decision::Allow)
        }
        Ok(CancelServerOutcome::TooLate {
            server_entry,
            state: srv_state,
        }) => {
            let next_state = if srv_state == "landed" {
                "settling"
            } else {
                "sent"
            };
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next_state,
                Some(server_entry),
                "",
            )?;
            Ok(Decision::Deny(late_cancel_reason(&r, Some(server_entry))))
        }
        Err(_) => Ok(Decision::pending(OFFLINE_CANCEL_PENDING)),
    }
}

/// 连上服务器做轻量 `hello`（推进会话代数、校验协议与服务器标识），再按精确 `request_id` 取消。
fn confirm_cancel_on_link(
    m: &Machine,
    link: &mut dyn Link,
    r: &Request,
) -> Result<CancelServerOutcome> {
    let id = m.machine_id()?.unwrap_or_default();
    let site = crate::identity::client_site(&m.git);
    let hello = link.call(json!({
        "op": "hello",
        "machine": id,
        "since": Value::Null,
        "site": site,
    }))?;
    let hello = crate::machine::checked(hello)?;
    if hello["protocol"].as_i64() != Some(PROTOCOL) {
        return crate::err("protocol", "协议版本不一致，留待下次同步处理");
    }
    let cached_srv = m.state.meta(SERVER_MACHINE_KEY)?.filter(|s| !s.is_empty());
    let live_srv = hello["server_machine"].as_str().filter(|s| !s.is_empty());
    if let (Some(old), Some(new)) = (cached_srv.as_deref(), live_srv)
        && old != new
    {
        return crate::err("offline", "服务器标识已变化，留待下次同步处理");
    }
    let mut session_link;
    let active: &mut dyn Link = match hello["session"].as_i64() {
        Some(epoch) if !id.is_empty() => {
            session_link = SessionLink {
                inner: link,
                machine: id,
                epoch,
            };
            &mut session_link
        }
        _ => link,
    };
    cancel_request_on_server(m, active, r)
}
