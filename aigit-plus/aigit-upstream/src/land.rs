//! 落地前被问（`aigit-upstream pre-land`）：排在 `aigit.preLand` 的最后。
//!
//! 本机不落地：把请求记下，由本机服务送到服务器排队，回答“还要等”。服务器
//! 落了，本机拉回主干时认出来；没落，本机服务 `aigit queue retry`，这次照抄
//! 服务器的原因不放行。这里不连网：断网时请求停在“还要等”。

use crate::Result;
use crate::config::Config;
use crate::local::State;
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

/// 回答一次落地前的问。
pub fn pre_land(git: &Git, input: &Value) -> Result<Decision> {
    let config = Config::load(git)?;
    if config.remote.is_none() {
        return Ok(Decision::Allow); // 没有上游：和现在一样只在本机
    }
    let reverts = !input["reverts"].is_null() || !input["to"].is_null();
    if reverts {
        let why =
            "这个仓库接了上游（aigit-upstream），撤回和退回主干要在服务器上做，本机不推进主干";
        return Ok(Decision::Deny(why.to_string()));
    }
    let (Some(entry), Some(change), Some(version)) = (
        input["entry"].as_i64(),
        input["change"]["id"].as_str(),
        input["version"].as_str(),
    ) else {
        return crate::err("usage", "落地前的输入里没有 entry、change.id 或 version");
    };
    let state = State::open(&git.data_dir)?;
    let r = state.ask(entry, change, version)?;
    match r.state.as_str() {
        "denied" | "told" => {
            state.move_request(entry, version, "denied", "told", None, &r.reason)?;
            Ok(Decision::Deny(r.reason))
        }
        _ => Ok(Decision::Pending(WAITING.to_string())),
    }
}
