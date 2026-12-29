//! 额外的操作随任务卡同步。操作号包含执行轮次和最近的停续指令，重读时返回同一份答复。
//! 请求记下办到哪一步：首次处理严格核对轮次和指令，正在等旧进程退出的换机可续办，失败时恢复原任务。
use crate::{
    assign,
    card::{Card, Cards, Order},
    handoff,
    history::History,
    state::{Close, Pause, State},
    wait::Wait,
};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    Stop {
        blocked: Option<String>,
    },
    Resume {
        say: Option<String>,
    },
    Move {
        on: String,
    },
    Drop {
        result: Option<String>,
    },
    Read {
        full: bool,
        log: bool,
        recent: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    machine: String,
    card: String,
    generation: u64,
    order: i64,
    operation: Operation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Stopping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Progress {
    stage: Stage,
    card: String,
    generation: u64,
    pause_order: i64,
    previous_state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_order: Option<Order>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_wait: Option<Wait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_result: Option<String>,
    #[serde(default)]
    previous_report_pending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Settled {
    request: Request,
    response: Value,
}

/// 随任务卡快照同步的请求与答复。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    #[serde(default)]
    requests: BTreeMap<String, Request>,
    #[serde(default)]
    answers: BTreeMap<String, Value>,
}

impl Mail {
    pub fn requested_from(&self, me: &str) -> bool {
        self.requests.values().any(|request| request.machine == me)
    }
}

/// 存放在本机 `<AIGIT_DIR>/card/relay` 的完整中继状态。
/// `progress` 和 `settled` 仅本机保存，不写进快照。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbox {
    #[serde(default)]
    requests: BTreeMap<String, Request>,
    #[serde(default)]
    answers: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    progress: BTreeMap<String, Progress>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    settled: BTreeMap<String, Settled>,
}

impl Outbox {
    pub fn read(root: &Path) -> Result<Self> {
        let path = root.join("relay");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
    fn save(&self, root: &Path) -> Result<()> {
        fsutil::write_atomic(
            &root.join("relay"),
            &serde_json::to_vec(self)?,
            false,
            false,
        )?;
        Ok(())
    }
    pub fn snapshot(&self) -> Mail {
        Mail {
            requests: self.requests.clone(),
            answers: self.answers.clone(),
        }
    }
    pub fn needs_receive(&self) -> bool {
        !self.answers.is_empty() || !self.progress.is_empty()
    }
}

pub fn queue(root: &Path, worker: &Card, machine: &str, operation: Operation) -> Result<String> {
    let request = Request {
        machine: machine.into(),
        card: worker.id.clone(),
        generation: worker.generation,
        order: worker.ordered_at(),
        operation,
    };
    let key = sha256_hex(&serde_json::to_vec(&request)?);
    let mut outbox = Outbox::read(root)?;
    if !outbox.requests.contains_key(&key) {
        // 后续读同一张卡时只同步本次所需的详情，避免长期刷新已经看完的旧日志。
        if matches!(request.operation, Operation::Read { .. }) {
            outbox.requests.retain(|_, old| {
                old.card != request.card || !matches!(old.operation, Operation::Read { .. })
            });
        } else {
            outbox.settled.remove(&key);
        }
        outbox.requests.insert(key.clone(), request);
        outbox.save(root)?;
    }
    Ok(key)
}

pub fn answer<'a>(cards: &'a Cards, machine: &str, key: &str) -> Option<&'a Value> {
    cards.mail.get(machine)?.answers.get(key)
}

pub fn has_pending_operation(cards: &Cards, card_id: &str) -> bool {
    cards.outgoing.requests.iter().any(|(key, request)| {
        request.card == card_id
            && !matches!(request.operation, Operation::Read { .. })
            && answer(cards, &request.machine, key).is_none()
    })
}

pub fn observe(cards: &Cards, card: &Card, row: &mut Value) {
    for (key, done) in &cards.outgoing.settled {
        if done.request.card != card.id {
            continue;
        }
        row["operations"][key] = json!({
            "request": done.request,
            "pending": false,
            "response": done.response,
        });
    }
    for (key, request) in &cards.outgoing.requests {
        if request.card != card.id || matches!(request.operation, Operation::Read { .. }) {
            continue;
        }
        let reply = answer(cards, &request.machine, key);
        row["operations"][key] =
            json!({"request":request,"pending":reply.is_none(),"response":reply});
    }
}

/// 收到执行机的答复后，把已答复且不再需要的停续、换机、放弃请求移出待发快照。
pub fn acknowledge(root: &Path, cards: &mut Cards) -> Result<bool> {
    let mut local = Outbox::read(root)?;
    let changed = settle_answered(&mut local, cards);
    if changed {
        local.save(root)?;
        cards.outgoing = local;
    }
    Ok(changed)
}

fn settle_answered(local: &mut Outbox, cards: &Cards) -> bool {
    let done: Vec<(String, Value)> = local
        .requests
        .iter()
        .filter(|(_, req)| !matches!(req.operation, Operation::Read { .. }))
        .filter_map(|(key, req)| {
            answer(cards, &req.machine, key).map(|reply| (key.clone(), reply.clone()))
        })
        .collect();
    if done.is_empty() {
        return false;
    }
    for (key, response) in done {
        if let Some(request) = local.requests.remove(&key) {
            local.settled.insert(key, Settled { request, response });
        }
    }
    true
}

/// 在写锁内消费发给这台机器的请求，并清理本机已收到答复的旧请求。返回本次放弃的卡号和是否有状态变化。
pub fn receive(
    git: &Git,
    work: &Path,
    root: &Path,
    cards: &mut Cards,
    me: &str,
    history: &History,
) -> Result<(Vec<String>, bool)> {
    let mut local = Outbox::read(root)?;
    let mut changed = settle_answered(&mut local, cards);
    let mut answers = BTreeMap::new();
    let mut progress = BTreeMap::new();
    let mut dropped = Vec::new();
    let mut seen = BTreeSet::new();
    for mail in cards.mail.values() {
        for (key, request) in &mail.requests {
            if request.machine != me {
                continue;
            }
            seen.insert(key.clone());
            let read = matches!(request.operation, Operation::Read { .. });
            if !read && let Some(known) = local.answers.get(key) {
                answers.insert(key.to_owned(), known.clone());
                continue;
            }
            let Some(card) = cards
                .items
                .iter_mut()
                .find(|c| c.id == request.card && c.machine.is_none())
            else {
                continue;
            };
            let step = if let Some(existing) = local.progress.get(key) {
                continue_move(git, work, root, card, history, me, request, existing)
            } else {
                apply_first(git, work, root, card, history, me, request, &mut dropped)
            };
            match step {
                Ok(Step::Waiting(next)) => {
                    progress.insert(key.to_owned(), next);
                }
                Ok(Step::Answered(value)) => {
                    answers.insert(key.to_owned(), value);
                }
                Err(error) => {
                    answers.insert(key.to_owned(), error_json(error));
                }
            }
        }
    }
    for (key, orphaned) in &local.progress {
        if seen.contains(key) {
            continue;
        }
        if let Some(card) = cards
            .items
            .iter_mut()
            .find(|c| c.id == orphaned.card && c.machine.is_none())
            && card.generation == orphaned.generation
            && card.plan.on.is_none()
            && card.state == State::Paused(Pause::Stopped)
            && card.ordered_at() == orphaned.pause_order
        {
            card.restore_after_move(
                orphaned.previous_state,
                orphaned.previous_order.clone(),
                orphaned.previous_wait.clone(),
                orphaned.previous_result.clone(),
                orphaned.previous_report_pending,
            );
            card.save(root)?;
            changed = true;
        }
    }
    if answers != local.answers || progress != local.progress {
        local.answers = answers;
        local.progress = progress;
        changed = true;
    }
    if changed {
        local.save(root)?;
        cards.outgoing = local;
    }
    Ok((dropped, changed))
}

enum Step {
    Waiting(Progress),
    Answered(Value),
}

fn ok_json(card: &Card) -> Value {
    json!({"ok":true,"state":card.label(),"generation":card.generation})
}

fn error_json(error: Error) -> Value {
    json!({"ok":false,"error":error.code,"message":error.message})
}

fn start_stopping(root: &Path, card: &mut Card) -> Result<Progress> {
    let previous_state = card.state;
    let previous_order = card.order.clone();
    let previous_wait = card.wait.clone();
    let previous_result = card.result.clone();
    let previous_report_pending = card.report_pending;
    let generation = card.generation;
    card.pause(Pause::Stopped, previous_result.clone());
    card.report_pending = false;
    let pause_order = card.ordered_at();
    card.save(root)?;
    Ok(Progress {
        stage: Stage::Stopping,
        card: card.id.clone(),
        generation,
        pause_order,
        previous_state,
        previous_order,
        previous_wait,
        previous_result,
        previous_report_pending,
    })
}

#[allow(clippy::too_many_arguments)]
fn continue_move(
    git: &Git,
    work: &Path,
    root: &Path,
    card: &mut Card,
    history: &History,
    me: &str,
    request: &Request,
    prog: &Progress,
) -> Result<Step> {
    if card.generation != prog.generation || card.plan.on.is_some() {
        return err("moved", "执行机器已经更换");
    }
    if card.closed() {
        return err("closed", "任务已经结束");
    }
    if card.state != State::Paused(Pause::Stopped) || card.ordered_at() != prog.pause_order {
        return err("changed", "卡上已有更新的指令");
    }
    let Operation::Move { on } = &request.operation else {
        return err("changed", "请求类型与进行中的交接不一致");
    };
    let still_running = match handoff::running(git, card) {
        Ok(running) => running,
        Err(error) => {
            card.restore_after_move(
                prog.previous_state,
                prog.previous_order.clone(),
                prog.previous_wait.clone(),
                prog.previous_result.clone(),
                prog.previous_report_pending,
            );
            card.save(root)?;
            return Ok(Step::Answered(error_json(error)));
        }
    };
    if still_running {
        return Ok(Step::Waiting(prog.clone()));
    }
    if let Err(error) = handoff::require_drafts(work, me, on) {
        card.restore_after_move(
            prog.previous_state,
            prog.previous_order.clone(),
            prog.previous_wait.clone(),
            prog.previous_result.clone(),
            prog.previous_report_pending,
        );
        card.save(root)?;
        return Ok(Step::Answered(error_json(error)));
    }
    let backup_order = card.order.clone();
    let backup_result = card.result.clone();
    card.result = prog.previous_result.clone();
    if let Some(order) = card.order.as_mut() {
        order.say = prog.previous_order.as_ref().and_then(|o| o.say.clone());
    }
    match handoff::pass(git, history, card, on.clone()) {
        Ok(()) => {
            card.save(root)?;
            Ok(Step::Answered(ok_json(card)))
        }
        Err(error) if error.is_code("running") => {
            card.order = backup_order;
            card.result = backup_result;
            Ok(Step::Waiting(prog.clone()))
        }
        Err(error) => {
            card.restore_after_move(
                prog.previous_state,
                prog.previous_order.clone(),
                prog.previous_wait.clone(),
                prog.previous_result.clone(),
                prog.previous_report_pending,
            );
            card.save(root)?;
            Ok(Step::Answered(error_json(error)))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_first(
    git: &Git,
    work: &Path,
    root: &Path,
    card: &mut Card,
    history: &History,
    me: &str,
    request: &Request,
    dropped: &mut Vec<String>,
) -> Result<Step> {
    if card.generation != request.generation || card.plan.on.is_some() {
        return err("moved", "执行机器已经更换");
    }
    if let Operation::Read { full, log, recent } = &request.operation {
        return Ok(Step::Answered(read(
            work, history, card, *full, *log, *recent,
        )?));
    }
    if card.closed() {
        return err("closed", "任务已经结束");
    }
    if card.ordered_at() != request.order {
        return err("changed", "卡上已有更新的指令");
    }
    match &request.operation {
        Operation::Stop { blocked } => {
            if !card.paused() {
                if blocked.is_some() {
                    card.pause(Pause::Blocked, blocked.clone());
                } else {
                    card.pause(Pause::Stopped, card.result.clone());
                }
            }
        }
        Operation::Resume { say } => {
            if !card.can_resume() {
                return err("not_stopped", "这张卡没有暂停或定时等待");
            }
            card.resume(say.clone());
        }
        Operation::Drop { result } => {
            card.finish(Close::Dropped, result.clone(), vec![]);
            dropped.push(card.id.clone());
        }
        Operation::Move { on } => {
            if on == me {
                return err("same_machine", "已经在这台机器上");
            }
            if !card.here() {
                return err("not_dispatched", "只能转交还在本机派工的卡");
            }
            handoff::require_drafts(work, me, on)?;
            if handoff::running(git, card)? {
                return Ok(Step::Waiting(start_stopping(root, card)?));
            }
            match handoff::pass(git, history, card, on.clone()) {
                Ok(()) => {}
                Err(error) if error.is_code("running") => {
                    return Ok(Step::Waiting(start_stopping(root, card)?));
                }
                Err(error) => return Err(error),
            }
        }
        Operation::Read { .. } => unreachable!(),
    }
    card.save(root)?;
    Ok(Step::Answered(ok_json(card)))
}

pub fn read(
    work: &Path,
    history: &History,
    card: &Card,
    full: bool,
    log: bool,
    recent: Option<usize>,
) -> Result<Value> {
    let mut data = json!({"ok":true});
    if full {
        let info = history.detail(card);
        for field in [
            "requests",
            "reply",
            "turns_available",
            "actual",
            "goal",
            "result",
            "lessons",
            "plan",
            "bounds",
            "files",
            "tests",
            "alters",
            "done_when",
        ] {
            data[field] = info[field].clone();
        }
    }
    if log {
        let path = card
            .log
            .as_ref()
            .ok_or_else(|| Error::new("no_log", "尚未生成派工日志"))?;
        data["log_text"] = json!(String::from_utf8_lossy(&fs::read(path)?));
    }
    if let Some(last) = recent {
        data["recent"] = assign::recent(work, history, card, last)?;
    }
    Ok(data)
}
