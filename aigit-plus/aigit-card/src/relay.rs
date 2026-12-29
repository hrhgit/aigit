//! 额外的操作随任务卡同步。操作号包含执行轮次和最近的停续指令，重读时返回同一份答复。
//! 请求记下办到哪一步：首次处理严格核对轮次和指令，正在等旧进程退出的换机可续办，失败时恢复原任务。
use crate::{
    assign,
    card::{Card, Cards},
    handoff::{self, progress},
    history::History,
    state::Close,
};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    Stop {
        blocked: Option<String>,
    },
    Resume {
        say: Option<String>,
    },
    ResumeConfigured {
        say: Option<String>,
        settings: crate::launch::Settings,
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
/// `settled` 只在请求方本机保存。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbox {
    #[serde(default)]
    requests: BTreeMap<String, Request>,
    #[serde(default)]
    answers: BTreeMap<String, Value>,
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
    pub fn needs_receive(&self, me: &str) -> bool {
        !self.answers.is_empty() || self.requests.values().any(|request| request.machine == me)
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
    cards
        .mail
        .get(machine)
        .and_then(|mail| mail.answers.get(key))
        .or_else(|| cards.outgoing.answers.get(key))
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
    let requests: BTreeMap<_, _> = cards
        .mail
        .values()
        .flat_map(|mail| &mail.requests)
        .chain(&local.requests)
        .filter(|(_, request)| request.machine == me)
        .map(|(key, request)| (key.clone(), request.clone()))
        .collect();
    let mut answers = BTreeMap::new();
    let mut dropped = Vec::new();
    // 先把本轮的指令都记好，再推进已受理的交接。
    let mut ordered: Vec<_> = requests.iter().collect();
    ordered.sort_by_key(|(_, request)| {
        (
            request.order,
            !matches!(request.operation, Operation::Move { .. }),
        )
    });
    for (key, request) in ordered {
        let read = matches!(request.operation, Operation::Read { .. });
        if !read && let Some(known) = local.answers.get(key) {
            answers.insert(key.clone(), known.clone());
            continue;
        }
        let Some(card) = cards
            .items
            .iter_mut()
            .find(|c| c.id == request.card && c.machine.is_none())
        else {
            continue;
        };
        if matches!(request.operation, Operation::Stop { .. }) {
            if let Some(done) = local.settled.get(key) {
                answers.insert(key.clone(), done.response.clone());
                continue;
            }
            if let Some(on) = &card.plan.on
                && card.moving.as_ref().is_some_and(|moving| {
                    moving.offered_stop(card, request.generation, request.order)
                })
            {
                // 发停卡时仍能看到原机等退出。现在只能由目标决定接手与叫停的先后。
                if !local.requests.contains_key(key) {
                    local.requests.insert(
                        key.clone(),
                        Request {
                            machine: on.clone(),
                            generation: card.generation,
                            order: card.ordered_at(),
                            ..request.clone()
                        },
                    );
                    changed = true;
                }
                continue;
            }
        }
        if let Some(known) = card.move_results.get(key) {
            answers.insert(key.clone(), known.clone());
        } else if !card
            .moving
            .as_ref()
            .is_some_and(|moving| moving.key == *key)
        {
            match apply_first(work, root, card, history, me, key, request, &mut dropped) {
                Ok(Some(value)) => {
                    answers.insert(key.clone(), value);
                }
                Ok(None) => {
                    changed = true;
                }
                Err(error) => {
                    answers.insert(key.clone(), error_json(error));
                }
            }
        }
    }
    changed |= progress::advance(git, work, root, cards, me, history)?;
    for (key, request) in &requests {
        if let Some(known) = cards
            .items
            .iter()
            .find(|card| card.id == request.card && card.machine.is_none())
            .and_then(|card| card.move_results.get(key))
        {
            answers.insert(key.clone(), known.clone());
        }
    }
    if answers != local.answers {
        local.answers = answers;
        changed = true;
    }
    // 本机换机也走同一个请求，答复无需经过一次远端同步。
    for key in requests.keys() {
        if let Some(answer) = local.answers.get(key)
            && let Some(request) = local.requests.remove(key)
        {
            local.settled.insert(
                key.clone(),
                Settled {
                    request,
                    response: answer.clone(),
                },
            );
            changed = true;
        }
    }
    if changed {
        local.save(root)?;
    }
    cards.outgoing = local;
    Ok((dropped, changed))
}

pub fn settled_answer<'a>(cards: &'a Cards, key: &str) -> Option<&'a Value> {
    cards.outgoing.settled.get(key).map(|done| &done.response)
}

pub fn stop_in_inbox(cards: &Cards, me: &str, id: &str) -> bool {
    cards
        .mail
        .values()
        .flat_map(|mail| mail.requests.values())
        .any(|request| {
            request.machine == me
                && request.card == id
                && matches!(request.operation, Operation::Stop { .. })
        })
}

fn ok_json(card: &Card) -> Value {
    json!({"ok":true,"state":card.label(),"generation":card.generation})
}

fn error_json(error: Error) -> Value {
    json!({"ok":false,"error":error.code,"message":error.message})
}

#[allow(clippy::too_many_arguments)]
fn apply_first(
    work: &Path,
    root: &Path,
    card: &mut Card,
    history: &History,
    me: &str,
    key: &str,
    request: &Request,
    dropped: &mut Vec<String>,
) -> Result<Option<Value>> {
    if card.generation != request.generation || card.plan.on.is_some() {
        return err("moved", "执行机器已经更换");
    }
    if let Operation::Read { full, log, recent } = &request.operation {
        return Ok(Some(read(work, history, card, *full, *log, *recent)?));
    }
    if card.closed() {
        return err("closed", "任务已经结束");
    }
    if card.ordered_at() != request.order {
        return err("changed", "卡上已有更新的指令");
    }
    if let Operation::Move { on } = &request.operation {
        if on == me {
            return err("same_machine", "已经在这台机器上");
        }
        if !card.here() {
            return err("not_dispatched", "只能转交还在本机派工的卡");
        }
        handoff::require_drafts(work, me, on)?;
        progress::begin(root, card, key, on)?;
        return Ok(None);
    }
    let mut next = card.clone();
    let mut note = None;
    match &request.operation {
        Operation::Stop { blocked } => {
            progress::stop(&mut next, blocked.clone());
        }
        Operation::Resume { say } | Operation::ResumeConfigured { say, .. } => {
            if !card.can_resume() {
                return err("not_stopped", "这张卡没有暂停或定时等待");
            }
            next.resume_only = false;
            if let Operation::ResumeConfigured { settings, .. } = &request.operation {
                note = settings.prepare(card)?;
                settings.apply(&mut next.plan);
                next.resume_only = true;
            }
            next.resume(say.clone());
        }
        Operation::Drop { result } => {
            progress::drop_unclaimed(&mut next, result.clone());
            next.finish(Close::Dropped, result.clone(), vec![]);
        }
        Operation::Move { .. } | Operation::Read { .. } => unreachable!(),
    }
    next.save(root)?;
    *card = next;
    if matches!(request.operation, Operation::Drop { .. }) {
        dropped.push(card.id.clone());
    }
    let mut answer = ok_json(card);
    if let Some(note) = note {
        answer["note"] = json!(note);
    }
    Ok(Some(answer))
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
