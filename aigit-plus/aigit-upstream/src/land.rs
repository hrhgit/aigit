//! 落地前与取消前被问（`aigit-upstream pre-land`）：
//!
//! - `stage: "land"`：不连网、不写 `state.db`、不碰 `pass.lock`，只读检查临时交接表
//!   `denials`/`want_cancel` 并回答“还要等”+ `auto: true` + `ask_cancel: true`；
//! - `stage: "cancel"`：
//!   - 先问本机内核当前条目与本机机器号，按确定 `request_id` 核对目标（本机调不起 `aigit` 时
//!     返环境故障 [`Decision::InfraDeny`]，绝不放行）；
//!   - 严格非阻塞尝试拿 `pass.lock`（抢不到记 `want_cancel` 立刻答 `pending` 防死锁）；
//!   - 联网时共用 [`Machine::handshake_for_cancel`] 与 [`PipeLink::connect_with_timeout`]，
//!     按 `if_request` 条件取消，并经唯一映射 [`outcome::cancel_hook_decision`] 生成回答；
//!   - 仅连不上/超时（`"offline"`）答断网 `pending`，其余错误一律按环境故障 [`Decision::InfraDeny`] 报。

use crate::Result;
use crate::config::Config;
use crate::link::Link;
use crate::local::State;
use crate::machine::{Machine, try_acquire_pass_lock};
use crate::pipe::PipeLink;
use crate::run::Runner;
use crate::up::ALLOW_CANCEL_ENV;
use crate::up::id::{LocalAsk, lookup_server_entry};
use crate::up::outcome::{CancelResult, cancel_hook_decision, cancel_on_server};
use aigit_plugin_kit::aigit::pre_land_answer;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::time::Duration;

/// 落地前/取消前程序的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Pending {
        reason: String,
        ask_cancel: bool,
        auto: bool,
    },
    Deny(String),
    /// 环境或插件基础设施故障：通知内核记 `infra: true` 与 `hook_infra` 警报。
    InfraDeny(String),
}

impl Decision {
    /// 自动收尾并持有取消权（`auto: true, ask_cancel: true`）：常驻同步会自动跟进并收尾。
    pub fn pending_auto_hold(reason: impl Into<String>) -> Self {
        Self::Pending {
            reason: reason.into(),
            ask_cancel: true,
            auto: true,
        }
    }

    /// 需人工介入但仍持有取消权（`auto: false, ask_cancel: true`），例如未卸载却删掉 `remote`。
    pub fn pending_hold(reason: impl Into<String>) -> Self {
        Self::Pending {
            reason: reason.into(),
            ask_cancel: true,
            auto: false,
        }
    }

    pub fn pending(reason: impl Into<String>) -> Self {
        Self::Pending {
            reason: reason.into(),
            ask_cancel: false,
            auto: false,
        }
    }

    /// 写到标准输出的那一行（放行时什么也不写）。
    pub fn to_json(&self) -> Option<Value> {
        match self {
            Decision::Allow => None,
            Decision::Pending {
                reason,
                ask_cancel,
                auto,
            } => {
                let mut val = pre_land_answer("pending", reason, &[], *ask_cancel);
                if *auto {
                    val["auto"] = Value::Bool(true);
                }
                Some(val)
            }
            Decision::Deny(why) => Some(pre_land_answer("deny", why, &[], false)),
            Decision::InfraDeny(why) => {
                let mut val = pre_land_answer("deny", why, &[], false);
                val["infra"] = Value::Bool(true);
                Some(val)
            }
        }
    }
}

pub fn waiting_reason(remote: &str) -> String {
    format!("在服务器 {remote} 上排队")
}

fn cancel_waiting_reason(remote: &str) -> String {
    format!("正在等待服务器 {remote} 确认取消")
}

const BUSY_CANCEL_PENDING: &str =
    "本机同步正在进行，已记下取消请求；本轮同步会向服务器确认取消，若服务器已落地则以主干为准";
const OFFLINE_CANCEL_PENDING: &str = "现在连不上服务器，已记下取消请求；联网同步后会自动向服务器确认取消，若服务器已落地则以主干为准";
const NO_REMOTE_INFLIGHT: &str = "未配置 aigit-upstream.remote，但本仓仍拦住本机落地；请配回远端同步，或确认后再运行 aigit upstream uninstall";
const NO_REMOTE_CANCEL_PENDING: &str = "未配置 aigit-upstream.remote，无法向服务器确认取消；请配回远端同步，或确认无在途请求后运行 aigit upstream uninstall";
const REPLACED_CANCEL_DENY: &str = "这条排队请求已被更新版本顶替，本次取消已过时";
const CANCEL_LINK_TIMEOUT: Duration = Duration::from_secs(15);

/// 回答一次 `pre-land` 询问：按 `stage` 分派给落地（`"land"`）或取消（`"cancel"`）。
pub fn pre_land(git: &Git, input: &Value) -> Result<Decision> {
    let config = Config::load(git)?;
    pre_land_with_config(git, &config, input)
}

/// 同 [`pre_land`]，复用已读配置快照。
pub fn pre_land_with_config(git: &Git, config: &Config, input: &Value) -> Result<Decision> {
    crate::role::check(config, crate::role::Need::ClientHook)?;
    match input["stage"].as_str() {
        Some("cancel") => pre_land_cancel(git, config, input, None),
        _ => pre_land_land(git, config, input),
    }
}

/// 供模拟测试用可替换连接测试 `stage: "cancel"`。
pub fn pre_land_cancel_with_link(
    git: &Git,
    input: &Value,
    link: &mut dyn Link,
) -> Result<Decision> {
    let config = Config::load(git)?;
    crate::role::check(&config, crate::role::Need::ClientHook)?;
    pre_land_cancel(git, &config, input, Some(link))
}

/// 在 `pre-land` 钩子内部只读查询本机中心：`Runner` 保留 `AIGIT_HOOK`，
/// 附加 `AIGIT_NO_RUNNER=1` 防止子 `aigit request` 递归拉起守护或队列执行器。
fn read_local_in_hook(git: &Git, req: Value) -> Value {
    let mut run = Runner::new(&git.common_dir);
    run.envs.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    run.request(&req)
}

/// 只读检查交接表里的拒绝原因或 `want_cancel`（本机号现取，支持新旧两种请求号）。
fn lookup_readonly_notes(git: &Git, ask: &LocalAsk) -> Result<(Option<String>, bool)> {
    let Some(st) = State::open_readonly(&git.data_dir)? else {
        return Ok((None, false));
    };
    let local_main = read_local_in_hook(git, json!({"op": "main"}));
    let Some(mid) = local_main["machine"].as_str().filter(|s| !s.is_empty()) else {
        return Ok((None, false));
    };
    let rid = ask.request_id(mid);
    let legacy = ask.legacy_request_id(mid);
    let denial = match st.denial(&rid)? {
        Some(why) => Some(why),
        None if legacy != rid => st.denial(&legacy)?,
        None => None,
    };
    let want_cancel =
        st.has_want_cancel(&rid)? || (legacy != rid && st.has_want_cancel(&legacy)?);
    Ok((denial, want_cancel))
}

/// `remote` 为空时的统一判定：仍由客户端拦住本机落地（如误删 `remote` 未卸载）时保留挂起保护，
/// 已卸载或单机仓直接放行且不建库。
fn decision_without_remote(
    git: &Git,
    config: &Config,
    ask: &LocalAsk,
    is_cancel: bool,
) -> Result<Decision> {
    let (denial, want_cancel) = lookup_readonly_notes(git, ask)?;
    if let Some(reason) = denial {
        return Ok(if is_cancel {
            Decision::Allow
        } else {
            Decision::Deny(reason)
        });
    }
    let blocked = config.role.lands_here_disabled || want_cancel;
    if !blocked {
        return Ok(Decision::Allow);
    }
    Ok(if is_cancel {
        Decision::pending(NO_REMOTE_CANCEL_PENDING)
    } else {
        Decision::pending_hold(NO_REMOTE_INFLIGHT)
    })
}

/// 回答一次落地前的问（普通落地、单次撤回和退回主干走同一套只读路径）。
fn pre_land_land(git: &Git, config: &Config, input: &Value) -> Result<Decision> {
    let ask = match LocalAsk::from_json(input) {
        Ok(ask) => ask,
        Err(e) if config.remote.is_none() => {
            if !config.role.lands_here_disabled {
                return Ok(Decision::Allow);
            }
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let Some(remote) = config.remote.as_deref() else {
        return decision_without_remote(git, config, &ask, false);
    };
    let (denial, want_cancel) = lookup_readonly_notes(git, &ask)?;
    if let Some(reason) = denial {
        return Ok(Decision::Deny(reason));
    }
    if want_cancel {
        return Ok(Decision::pending_auto_hold(cancel_waiting_reason(remote)));
    }
    Ok(Decision::pending_auto_hold(waiting_reason(remote)))
}

enum LocalVerify {
    Ready {
        machine_id: String,
        input_rid: String,
    },
    Early(Decision),
}

/// 在钩子内向本机中心核对 `entry` 与本机 `machine_id`：
/// 调不起 `aigit` 或非 `not_found` 错误返 [`Decision::InfraDeny`]，已被原位换版返 `Deny`。
fn verify_local_cancel_target(git: &Git, ask: &LocalAsk) -> LocalVerify {
    let local_entry = read_local_in_hook(git, json!({"op": "entry", "entry": ask.entry}));
    if local_entry["ok"] != true {
        if local_entry["error"] == "not_found" {
            return LocalVerify::Early(Decision::Allow);
        }
        let msg = local_entry["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("调用本机 aigit 失败");
        return LocalVerify::Early(Decision::InfraDeny(format!(
            "查不到本机排队记录，无法确认取消：{msg}"
        )));
    }
    let local_main = read_local_in_hook(git, json!({"op": "main"}));
    let Some(machine_id) = local_main["machine"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        let msg = local_main["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("拿不到本机机器号");
        return LocalVerify::Early(Decision::InfraDeny(format!(
            "拿不到本机机器号，无法确认取消：{msg}"
        )));
    };
    let live_ask = match LocalAsk::from_json(&local_entry) {
        Ok(a) => a,
        Err(e) => return LocalVerify::Early(Decision::InfraDeny(e.message)),
    };
    let input_rid = ask.request_id(&machine_id);
    if input_rid != live_ask.request_id(&machine_id) {
        return LocalVerify::Early(Decision::Deny(REPLACED_CANCEL_DENY.to_string()));
    }
    LocalVerify::Ready {
        machine_id,
        input_rid,
    }
}

/// 回答一次 `stage: "cancel"` 询问：按确定 `request_id` 核对本机与服务器，
/// 仅断网/超时回答 `pending`，其余本机/身份/协议/库错误一律返 [`Decision::InfraDeny`]。
fn pre_land_cancel(
    git: &Git,
    config: &Config,
    input: &Value,
    custom_link: Option<&mut dyn Link>,
) -> Result<Decision> {
    let ask = LocalAsk::from_json(input)?;
    if config.remote.is_none() {
        return match decision_without_remote(git, config, &ask, true) {
            Ok(dec) => Ok(dec),
            Err(e) => Ok(Decision::InfraDeny(e.message)),
        };
    }

    let (machine_id, input_rid) = match verify_local_cancel_target(git, &ask) {
        LocalVerify::Ready {
            machine_id,
            input_rid,
        } => (machine_id, input_rid),
        LocalVerify::Early(dec) => return Ok(dec),
    };

    // 本机同步已在持有 pass.lock 时确认服务器取消，精准核对 request_id 后直接放行。
    if std::env::var(ALLOW_CANCEL_ENV).ok().as_deref() == Some(input_rid.as_str()) {
        return Ok(Decision::Allow);
    }

    let state = match State::open(&git.data_dir) {
        Ok(s) => s,
        Err(e) => return Ok(Decision::InfraDeny(e.message)),
    };
    if state.denial(&input_rid)?.is_some() {
        return Ok(Decision::Allow);
    }
    // 非阻塞尝试拿 pass.lock；同步正在持锁时记 want_cancel 立刻答 pending 防死锁。
    let _lock = match try_acquire_pass_lock(&git.data_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            if let Err(e) = state.note_want_cancel(&input_rid) {
                return Ok(Decision::InfraDeny(e.message));
            }
            return Ok(Decision::pending(BUSY_CANCEL_PENDING));
        }
        Err(e) => return Ok(Decision::InfraDeny(e.message)),
    };

    let mut machine = match Machine::from_git(git.clone()) {
        Ok(m) => m,
        Err(e) => return Ok(Decision::InfraDeny(e.message)),
    };
    machine
        .run
        .envs
        .push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let res = match custom_link {
        Some(link) => confirm_cancel_on_link(&machine, link, &machine_id, &ask),
        None => connect_and_confirm_cancel(git, config, &machine, &machine_id, &ask),
    };
    match res {
        Ok(CancelResult::Pending { reason, .. }) => {
            if let Err(e) = state.note_want_cancel(&input_rid) {
                return Ok(Decision::InfraDeny(e.message));
            }
            Ok(Decision::pending(reason))
        }
        Ok(other) => {
            let _ = state.clear_want_cancel(&input_rid);
            Ok(cancel_hook_decision(ask.kind, &other))
        }
        Err(e) if e.code == "offline" => {
            if let Err(se) = state.note_want_cancel(&input_rid) {
                return Ok(Decision::InfraDeny(se.message));
            }
            Ok(Decision::pending(OFFLINE_CANCEL_PENDING))
        }
        Err(e) => Ok(Decision::InfraDeny(e.message)),
    }
}

fn connect_and_confirm_cancel(
    git: &Git,
    config: &Config,
    machine: &Machine,
    machine_id: &str,
    ask: &LocalAsk,
) -> Result<CancelResult> {
    let mut pipe = PipeLink::connect_with_timeout(git, config, CANCEL_LINK_TIMEOUT)?;
    confirm_cancel_on_link(machine, &mut pipe, machine_id, ask)
}

fn confirm_cancel_on_link(
    m: &Machine,
    link: &mut dyn Link,
    machine_id: &str,
    ask: &LocalAsk,
) -> Result<CancelResult> {
    m.handshake_for_cancel(link, machine_id)?;
    let Some((matched_rid, srv_e)) = lookup_server_entry(link, machine_id, ask)? else {
        return Ok(CancelResult::Canceled);
    };
    cancel_on_server(link, &matched_rid, &srv_e)
}
