//! 落地前与取消前被问（`aigit-upstream pre-land`）：
//!
//! - `stage: "land"`：不连网、不碰 `pass.lock`，记下请求并回答“还要等”+ `ask_cancel: true`
//!   （`state.db` 缺行且内核 `attempt > 1` 时按 `sending` 重建，防删库后误走本地取消，upformal3 #20）。
//! - `stage: "cancel"`：
//!   - 严格非阻塞尝试拿 `pass.lock`（`try_acquire_pass_lock`）：抢不到就原子写 `cancel_pending`
//!     立刻答 `pending`，彻底消除与 `Machine::pass` 的 AB-BA 死锁（S3/S4）；
//!   - 联网确认使用统一 [`find_and_cancel_on_server`] 与 15 秒总超时预算 `PipeLink.deadline`（S3）；
//!   - 凡放行取消（含 `new` 与在线确认成功）一律迁到 `canceling` 而非直接写 `canceled`，
//!     防止放行后落盘前崩溃被误转为 `rejected`（M5）；
//!   - 严格校验 `(entry, change, version, reverts, rollback_to)`，原位换版竞争下绝不误杀新版（S5）。

use crate::config::Config;
use crate::identity::SERVER_MACHINE_KEY;
use crate::link::Link;
use crate::local::{Ask, Request, State};
use crate::machine::{Machine, SessionLink, try_acquire_pass_lock};
use crate::pipe::PipeLink;
use crate::run::Runner;
use crate::up::{
    CancelServerOutcome, CancelTarget, find_and_cancel_on_server, late_cancel_reason,
    shared_cancel_reason,
};
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::aigit::pre_land_answer;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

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

    /// 需人工介入但仍持有取消权（`auto: false, ask_cancel: true`），例如在途请求缺 `remote`。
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
        }
    }
}

pub const WAITING: &str = "在服务器上排队（aigit-upstream）";
const CANCEL_WAITING: &str = "正在等待服务器确认取消（aigit-upstream）";
const BUSY_CANCEL_PENDING: &str =
    "本机同步正在进行，已记下取消请求；本轮同步会向服务器确认取消，若服务器已落地则以主干为准";
const OFFLINE_CANCEL_PENDING: &str = "现在连不上服务器，已记下取消请求；联网同步后会自动向服务器确认取消，若服务器已落地则以主干为准";
const NO_REMOTE_INFLIGHT: &str = "未配置 aigit-upstream.remote，但这条请求已送到服务器或待收尾；请配回远端同步，或确认后再运行 aigit upstream uninstall";
const NO_REMOTE_CANCEL_PENDING: &str = "未配置 aigit-upstream.remote，无法向服务器确认取消已送出的请求；请配回远端同步，或确认无在途请求后运行 aigit upstream uninstall";
const REPLACED_CANCEL_DENY: &str = "这条排队请求已被更新版本顶替，本次取消已过时";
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

/// `remote` 临时为空时先只读核对 `state.db`（S11）：若该 `entry` 已送到服务器或在收尾，
/// 仍返回带 `ask_cancel: true` 的 `pending`（或对应终态拒绝），防止被内核折成匿名 `waiting`
/// 剥离取消确认权，或误在本地重复落地；从未送出（`new`）或无记录时照常放行且不建库。
fn decision_without_remote(git: &Git, input: &Value) -> Result<Decision> {
    let Some(st) = State::open_readonly(&git.data_dir)? else {
        return Ok(Decision::Allow);
    };
    let Some(entry) = input["entry"].as_i64() else {
        return Ok(Decision::Allow);
    };
    let Some(r) = st.request(entry)? else {
        return Ok(Decision::Allow);
    };
    let change = input["change"]["id"].as_str().unwrap_or("");
    let version = input["version"].as_str().unwrap_or("");
    let reverts = input["reverts"].as_str().unwrap_or("");
    let rollback_to = input["to"].as_str().unwrap_or("");
    if r.change != change
        || r.version != version
        || r.reverts != reverts
        || r.rollback_to != rollback_to
    {
        return Ok(Decision::Allow);
    }
    match r.state.as_str() {
        "denied" | "told" => Ok(Decision::Deny(r.reason)),
        "noop" => Ok(Decision::Deny(
            "服务器判定这次落地没有改动（noop），主干随后又有变化；请同步后按需重新请求".into(),
        )),
        "landed" | "settling" if !rollback_to.is_empty() => Ok(Decision::Deny(
            "服务器已经完成了这次退回主干（主干随后又有新变化），本机不再重复退回".into(),
        )),
        "landed" => Ok(Decision::Deny(
            "服务器已落地但随后被撤回或退回，请同步后按需重新请求".into(),
        )),
        "canceled" => Ok(Decision::Deny("这个请求已在服务器上取消，不再落地".into())),
        "sending" | "sent" | "cancel_pending" | "canceling" | "settling" => {
            Ok(Decision::pending_hold(NO_REMOTE_INFLIGHT))
        }
        _ => Ok(Decision::Allow),
    }
}

/// 回答一次落地前的问（普通落地、单次撤回和退回主干走同一套排队转发）。
fn pre_land_land(git: &Git, input: &Value) -> Result<Decision> {
    let config = Config::load(git)?;
    if config.remote.is_none() {
        return decision_without_remote(git, input);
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
    let attempt = input["attempt"].as_i64().unwrap_or(1);
    let state = State::open(&git.data_dir)?;
    let r = state.ask_with_attempt(
        Ask {
            entry,
            change,
            version,
            reverts,
            rollback_to,
            who: &who,
        },
        attempt,
    )?;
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
            let why = "这个请求已在服务器上取消，不再落地";
            state.move_request(entry, version, "canceled", "told", None, why)?;
            Ok(Decision::Deny(why.to_string()))
        }
        // M5：`canceling` 仍在等内核提交取消，重问时继续答 pending（不误判为 rejected）。
        "cancel_pending" | "canceling" => Ok(Decision::pending_auto_hold(CANCEL_WAITING)),
        _ => Ok(Decision::pending_auto_hold(WAITING)),
    }
}

struct CancelInput<'a> {
    entry: i64,
    change: &'a str,
    version: &'a str,
    reverts: &'a str,
    rollback_to: &'a str,
}

impl<'a> CancelInput<'a> {
    fn parse(input: &'a Value) -> Result<Self> {
        let Some(entry) = input["entry"].as_i64() else {
            return crate::err("usage", "取消前的输入里没有 entry");
        };
        let change = input["change"]
            .as_str()
            .or_else(|| input["change"]["id"].as_str())
            .unwrap_or("");
        Ok(Self {
            entry,
            change,
            version: input["version"].as_str().unwrap_or(""),
            reverts: input["reverts"].as_str().unwrap_or(""),
            rollback_to: input["to"].as_str().unwrap_or(""),
        })
    }

    fn as_ask(&self) -> Ask<'a> {
        Ask {
            entry: self.entry,
            change: self.change,
            version: self.version,
            reverts: self.reverts,
            rollback_to: self.rollback_to,
            who: "",
        }
    }

    fn matches_row(&self, r: &Request) -> bool {
        r.change == self.change
            && r.version == self.version
            && r.reverts == self.reverts
            && r.rollback_to == self.rollback_to
    }

    fn matches_local_entry(&self, local: &Value) -> bool {
        if !self.reverts.is_empty() {
            local["reverts"].as_str() == Some(self.reverts)
        } else if !self.rollback_to.is_empty() {
            local["to"].as_str() == Some(self.rollback_to)
        } else {
            local["change"].as_str() == Some(self.change)
                && local["version"].as_str() == Some(self.version)
                && local["reverts"].is_null()
                && local["to"].is_null()
        }
    }
}

/// 已经在本机状态机里明确可放行或必拒绝的状态，直接得出结论，不占 `pass.lock`、不连网。
/// `new` 一律先迁到 `canceling` 而非直接写 `canceled`（M5），由同步 `finish_canceling` 统一收尾。
fn fast_cancel_decision(state: &State, r: &Request) -> Result<Option<Decision>> {
    match r.state.as_str() {
        "new" => {
            if state.move_request(r.entry, &r.version, "new", "canceling", None, "本机取消了")?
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

/// 在 `pre-land` 钩子内部只读查询本机队列项：显式传 `AIGIT_HOOK=1` 与 `AIGIT_NO_RUNNER=1`，
/// 防止子 `aigit request` 递归触发 `onEvent`/拉起后台守护进程或队列执行器。
fn read_local_entry_in_hook(git: &Git, entry: i64) -> Value {
    let mut run = Runner::new(&git.common_dir);
    run.envs.push(("AIGIT_HOOK".into(), "1".into()));
    run.envs.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    run.request(&json!({"op": "entry", "entry": entry}))
}

/// 处理 `state.db` 已有 `entry` 但目标与本次 `stage: "cancel"` 输入不符的情形（S5）：
/// - 若本机内核队列该 `entry` 已是别的目标，说明本次取消请求过时，拒绝并不碰新版；
/// - 若内核队列该 `entry` 确实是本次输入（原位换版后尚未触发 `pre-land(land)` 即取消新版），
///   把旧行（若曾送出）移进 `superseded`，将本行改为新版的 `canceling` 并放行。
fn handle_cancel_target_mismatch(
    git: &Git,
    state: &State,
    ci: &CancelInput<'_>,
) -> Result<Decision> {
    let local = read_local_entry_in_hook(git, ci.entry);
    if local["ok"] == true && !ci.matches_local_entry(&local) {
        return Ok(Decision::Deny(REPLACED_CANCEL_DENY.to_string()));
    }
    if local["ok"] == true {
        state.replace_with_canceling(ci.as_ask())?;
        return Ok(Decision::Allow);
    }
    Ok(Decision::Deny(REPLACED_CANCEL_DENY.to_string()))
}

/// 回答一次 `stage: "cancel"` 询问：绝不阻塞等 `pass.lock`（S3），统一走 [`find_and_cancel_on_server`]。
fn pre_land_cancel(
    git: &Git,
    input: &Value,
    custom_link: Option<&mut dyn Link>,
) -> Result<Decision> {
    let ci = CancelInput::parse(input)?;
    let config = Config::load(git)?;
    if config.remote.is_none() {
        // S11：即使删了 remote，若旧 state.db 里该请求已 settling/landed 仍拒绝谎报取消；
        // 若仍在途（sending/sent/cancel_pending）无法问服务器，答 pending 防止本地谎报已取消。
        if let Some(st) = State::open_readonly(&git.data_dir)?
            && let Some(r) = st.request(ci.entry)?
            && ci.matches_row(&r)
        {
            if matches!(r.state.as_str(), "settling" | "landed") {
                return Ok(Decision::Deny(late_cancel_reason(&r, r.server_entry)));
            }
            if matches!(r.state.as_str(), "sending" | "sent" | "cancel_pending") {
                return Ok(Decision::pending(NO_REMOTE_CANCEL_PENDING));
            }
        }
        return Ok(Decision::Allow);
    }

    let state = State::open(&git.data_dir)?;
    // S5：先核对本机中心队列该 entry 当前目标，若已被更新版本原位顶替，立刻拒绝过时取消。
    let local = read_local_entry_in_hook(git, ci.entry);
    if local["ok"] == true && !ci.matches_local_entry(&local) {
        return Ok(Decision::Deny(REPLACED_CANCEL_DENY.to_string()));
    }
    if let Some(existing) = state.request(ci.entry)? {
        if !ci.matches_row(&existing) {
            return handle_cancel_target_mismatch(git, &state, &ci);
        }
        if let Some(dec) = fast_cancel_decision(&state, &existing)? {
            return Ok(dec);
        }
    }

    // S3：非阻塞尝试拿 pass.lock；同步正在持锁时立刻落盘 cancel_pending 并答 pending，彻底防死锁。
    let Some(_lock) = try_acquire_pass_lock(&git.data_dir)? else {
        return mark_pending_without_lock(git, &state, &ci);
    };

    let Some(r) = state.mark_cancel_pending_exact(ci.as_ask())? else {
        return handle_cancel_target_mismatch(git, &state, &ci);
    };
    if let Some(dec) = fast_cancel_decision(&state, &r)? {
        return Ok(dec);
    }
    let machine = Machine::from_git(git.clone())?;
    let outcome = match custom_link {
        Some(link) => confirm_cancel_on_link(&machine, link, &r),
        None => connect_and_confirm_cancel(git, &config, &machine, &r),
    };
    apply_cancel_outcome(&state, &r, outcome)
}

fn mark_pending_without_lock(git: &Git, state: &State, ci: &CancelInput<'_>) -> Result<Decision> {
    let Some(r) = state.mark_cancel_pending_exact(ci.as_ask())? else {
        return handle_cancel_target_mismatch(git, state, ci);
    };
    if let Some(dec) = fast_cancel_decision(state, &r)? {
        return Ok(dec);
    }
    Ok(Decision::pending(BUSY_CANCEL_PENDING))
}

fn connect_and_confirm_cancel(
    git: &Git,
    config: &Config,
    machine: &Machine,
    r: &Request,
) -> Result<CancelServerOutcome> {
    let mut pipe = PipeLink::connect(git, config)?;
    pipe.timeout = CANCEL_LINK_TIMEOUT;
    pipe.deadline = Some(Instant::now() + CANCEL_LINK_TIMEOUT);
    confirm_cancel_on_link(machine, &mut pipe, r)
}

fn apply_cancel_outcome(
    state: &State,
    r: &Request,
    outcome: Result<CancelServerOutcome>,
) -> Result<Decision> {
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
            // M5：迁入 `canceling` 而非直接 `canceled`，防止返回后崩溃被重问误判为 rejected。
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                "canceling",
                server_entry,
                "本机取消了",
            )?;
            Ok(Decision::Allow)
        }
        Ok(CancelServerOutcome::TooLate {
            server_entry,
            state: srv_state,
        }) => {
            let next = if srv_state == "landed" {
                "settling"
            } else {
                "sent"
            };
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next,
                Some(server_entry),
                "",
            )?;
            Ok(Decision::Deny(late_cancel_reason(r, Some(server_entry))))
        }
        Ok(CancelServerOutcome::SharedInLine { server_entry, .. }) => {
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                "sent",
                Some(server_entry),
                "",
            )?;
            Ok(Decision::Deny(shared_cancel_reason(r, server_entry)))
        }
        Ok(CancelServerOutcome::Refused {
            server_entry,
            reason,
        }) => {
            state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                "sent",
                Some(server_entry),
                &reason,
            )?;
            Ok(Decision::Deny(reason))
        }
        Ok(CancelServerOutcome::Pending {
            server_entry,
            reason,
        }) => {
            let _ =
                state.set_server_entry_if_cancel_pending(r.entry, &r.version, Some(server_entry));
            Ok(Decision::pending(reason))
        }
        Err(_) => Ok(Decision::pending(OFFLINE_CANCEL_PENDING)),
    }
}

/// 连上服务器做轻量 `hello`（推进会话代数、校验协议与服务器标识），再按统一入口确认取消。
fn confirm_cancel_on_link(
    m: &Machine,
    link: &mut dyn Link,
    r: &Request,
) -> Result<CancelServerOutcome> {
    let id = m.machine_id()?.unwrap_or_default();
    if id.is_empty() {
        return crate::err("aigit", "拿不到本机机器号，留待下次同步处理");
    }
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
        Some(epoch) => {
            session_link = SessionLink {
                inner: link,
                machine: id,
                epoch,
            };
            &mut session_link
        }
        None => link,
    };
    find_and_cancel_on_server(m, active, &CancelTarget::from_request(r))
}
