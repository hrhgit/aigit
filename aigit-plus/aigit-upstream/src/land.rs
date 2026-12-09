//! 落地前与取消前被问（`aigit-upstream pre-land`）：
//!
//! - `stage: "land"`：不连网、不写 `state.db`、不碰 `pass.lock`，只读检查交接表
//!   `denials`（服务器已经了结，本机照它收尾）/`want_cancel` 并回答“还要等”+ `auto: true` + `ask_cancel: true`；
//! - `stage: "cancel"`：
//!   - 先问本机内核当前条目与本机机器号，按确定 `request_id` 核对目标（本机调不起 `aigit` 时
//!     返环境故障 [`Decision::InfraDeny`]，绝不放行）；
//!   - 只读命中 `denials`（服务器已经了结）直接放行，不碰 `pass.lock`、不连服务器；
//!   - 否则按 `pass.lock -> state.db -> RPC` 锁序先非阻塞尝试拿 `pass.lock`（抢不到才开库记 `want_cancel` 立刻答 `pending` 防死锁）；
//!   - 拿到锁后只开一条读写连接，经 [`Machine::handshake`] 与统一作废入口 [`crate::up::retire_request`]
//!     先向服务器发 `cancel {if_request}` 了结，再经 [`outcome::retire_hook_decision`] 生成回答；
//!   - 仅连不上/超时（`"offline"`）答断网 `pending`，其余错误一律按环境故障 [`Decision::InfraDeny`] 报。

use crate::Result;
use crate::config::Config;
use crate::link::Link;
use crate::local::{Denial, State};
use crate::machine::{Machine, try_acquire_pass_lock};
use crate::pipe::PipeLink;
use crate::run::Runner;
use crate::up::id::LocalAsk;
use crate::up::outcome::retire_hook_decision;
use crate::up::{RetireMode, RetireOutcome, RetireTarget, retire_request};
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

fn canceled_settling_reason(remote: &str) -> String {
    format!("服务器 {remote} 已取消，等本机收尾")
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

/// 优先从内核传入的 `pre-land` 输入读取中心机器号；旧内核未传时走 `compat` 回退读 `op:"main"`。
fn machine_id_from_input(git: &Git, input: &Value) -> std::result::Result<String, String> {
    if let Some(mid) = input["machine"].as_str().filter(|s| !s.is_empty()) {
        return Ok(mid.to_string());
    }
    crate::compat::read_machine_id_in_hook(git)
}

enum ReadonlyNotes {
    Notes {
        denial: Option<Denial>,
        want_cancel: bool,
    },
    InfraDeny(String),
}

/// 只读检查交接表里的拒绝/取消记录或 `want_cancel`（机器号直接取自输入，旧内核回退读 `op:"main"`）。
fn lookup_readonly_notes(git: &Git, input: &Value, ask: &LocalAsk) -> Result<ReadonlyNotes> {
    let mid = match machine_id_from_input(git, input) {
        Ok(mid) => mid,
        Err(msg) => {
            return Ok(ReadonlyNotes::InfraDeny(format!(
                "拿不到本机机器号，无法检查交接记录：{msg}"
            )));
        }
    };
    let Some(st) = State::open_readonly(&git.data_dir)? else {
        return Ok(ReadonlyNotes::Notes {
            denial: None,
            want_cancel: false,
        });
    };
    let denial = st.denial_for(&mid, ask)?;
    let rid = ask.request_id(&mid);
    let want_cancel = st.has_want_cancel(&rid)?;
    Ok(ReadonlyNotes::Notes {
        denial,
        want_cancel,
    })
}

/// `remote` 为空时的统一判定：仍由客户端拦住本机落地（如误删 `remote` 未卸载）时保留挂起保护，
/// 已卸载或单机仓直接放行且不建库。
fn decision_without_remote(
    git: &Git,
    config: &Config,
    input: &Value,
    ask: &LocalAsk,
    is_cancel: bool,
) -> Result<Decision> {
    let (denial, want_cancel) = match lookup_readonly_notes(git, input, ask)? {
        ReadonlyNotes::Notes {
            denial,
            want_cancel,
        } => (denial, want_cancel),
        ReadonlyNotes::InfraDeny(why) => return Ok(Decision::InfraDeny(why)),
    };
    match denial {
        Some(Denial::Rejected(reason)) => {
            return Ok(if is_cancel {
                Decision::Allow
            } else {
                Decision::Deny(reason)
            });
        }
        Some(Denial::Canceled) if is_cancel => return Ok(Decision::Allow),
        _ => {}
    }
    let blocked =
        config.role.lands_here_disabled || want_cancel || matches!(denial, Some(Denial::Canceled));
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
        return decision_without_remote(git, config, input, &ask, false);
    };
    let (denial, want_cancel) = match lookup_readonly_notes(git, input, &ask)? {
        ReadonlyNotes::Notes {
            denial,
            want_cancel,
        } => (denial, want_cancel),
        ReadonlyNotes::InfraDeny(why) => return Ok(Decision::InfraDeny(why)),
    };
    match denial {
        Some(Denial::Rejected(reason)) => Ok(Decision::Deny(reason)),
        Some(Denial::Canceled) => Ok(Decision::pending_auto_hold(canceled_settling_reason(
            remote,
        ))),
        None if want_cancel => Ok(Decision::pending_auto_hold(cancel_waiting_reason(remote))),
        None => Ok(Decision::pending_auto_hold(waiting_reason(remote))),
    }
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
fn verify_local_cancel_target(git: &Git, input: &Value, ask: &LocalAsk) -> LocalVerify {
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
    let machine_id = match machine_id_from_input(git, input) {
        Ok(mid) => mid,
        Err(msg) => {
            return LocalVerify::Early(Decision::InfraDeny(format!(
                "拿不到本机机器号，无法确认取消：{msg}"
            )));
        }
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
        return match decision_without_remote(git, config, input, &ask, true) {
            Ok(dec) => Ok(dec),
            Err(e) => Ok(Decision::InfraDeny(e.message)),
        };
    }

    let (machine_id, input_rid) = match verify_local_cancel_target(git, input, &ask) {
        LocalVerify::Ready {
            machine_id,
            input_rid,
        } => (machine_id, input_rid),
        LocalVerify::Early(dec) => return Ok(dec),
    };

    // `denials` 里的每一行都已由服务器了结：命中即放行，不碰 `pass.lock`、不连服务器。
    match State::open_readonly(&git.data_dir) {
        Ok(Some(ro)) if ro.denial_for(&machine_id, &ask)?.is_some() => {
            return Ok(Decision::Allow);
        }
        Ok(_) => {}
        Err(e) => return Ok(Decision::InfraDeny(e.message)),
    }
    // 严格遵守 `pass.lock -> state.db -> RPC` 锁序：先非阻塞尝试拿 `pass.lock`，再开读写 `state.db`。
    let _lock = match try_acquire_pass_lock(&git.data_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let state = match State::open(&git.data_dir) {
                Ok(s) => s,
                Err(e) => return Ok(Decision::InfraDeny(e.message)),
            };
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
    if machine.state.denial_for(&machine_id, &ask)?.is_some() {
        return Ok(Decision::Allow);
    }
    machine
        .run
        .envs
        .push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let res = match custom_link {
        Some(link) => confirm_cancel_on_link(&mut machine, link, &machine_id, &input_rid, &ask),
        None => {
            connect_and_confirm_cancel(git, config, &mut machine, &machine_id, &input_rid, &ask)
        }
    };
    match res {
        Ok(RetireOutcome::Pending { reason }) => {
            if let Err(e) = machine.state.note_want_cancel(&input_rid) {
                return Ok(Decision::InfraDeny(e.message));
            }
            Ok(Decision::pending(reason))
        }
        Ok(other) => Ok(retire_hook_decision(ask.kind, &other)),
        Err(e)
            if matches!(
                crate::reaction::classify(&e.code),
                crate::reaction::Reaction::Offline
            ) =>
        {
            if let Err(se) = machine.state.note_want_cancel(&input_rid) {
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
    machine: &mut Machine,
    machine_id: &str,
    rid: &str,
    ask: &LocalAsk,
) -> Result<RetireOutcome> {
    let mut pipe = PipeLink::connect_with_timeout(git, config, CANCEL_LINK_TIMEOUT)?;
    confirm_cancel_on_link(machine, &mut pipe, machine_id, rid, ask)
}

fn confirm_cancel_on_link(
    m: &mut Machine,
    link: &mut dyn Link,
    machine_id: &str,
    rid: &str,
    ask: &LocalAsk,
) -> Result<RetireOutcome> {
    let site = crate::identity::client_site(&m.git);
    m.handshake(link, machine_id, Value::Null, &site, None, None, true)?;
    retire_request(
        m,
        link,
        machine_id,
        rid,
        RetireTarget::HookOnly(ask),
        RetireMode::Cancel,
    )
}
