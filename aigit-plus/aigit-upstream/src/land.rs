//! 落地前被问（`aigit-upstream pre-land`）：排在 `aigit.preLand` 的最后。
//!
//! 本机不落地：把请求记下，由本机服务送到服务器排队，回答“还要等”。服务器
//! 落了，本机拉回主干时认出来；没落，本机服务 `aigit queue retry`，这次照抄
//! 服务器的原因不放行。这里不连网：断网时请求停在“还要等”。

use crate::Result;
use crate::config::Config;
use crate::local::{Ask, State};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

/// 落地前程序的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Pending(String),
    Deny(String),
}

impl Decision {
    /// 写到标准输出的那一行（放行时什么也不写）。
    pub fn to_json(&self) -> Option<Value> {
        match self {
            Decision::Allow => None,
            Decision::Pending(why) => Some(json!({"decision": "pending", "reason": why})),
            Decision::Deny(why) => Some(json!({"decision": "deny", "reason": why})),
        }
    }
}

pub const WAITING: &str = "在服务器上排队（aigit-upstream）";

/// 回答一次落地前的问（普通落地、单次撤回和退回主干走同一套排队转发）。
pub fn pre_land(git: &Git, input: &Value) -> Result<Decision> {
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
        _ => Ok(Decision::Pending(WAITING.to_string())),
    }
}
