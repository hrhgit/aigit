//! 额外的操作随任务卡同步。操作号包含执行轮次和最近的停续指令，重读时返回同一份答复。
use crate::{
    assign,
    card::{Card, Cards},
    handoff,
    history::History,
    state::Pause,
};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Serialize, Deserialize)]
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
    Read {
        full: bool,
        log: bool,
        recent: Option<usize>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Request {
    machine: String,
    card: String,
    generation: u64,
    order: i64,
    operation: Operation,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Mail {
    requests: BTreeMap<String, Request>,
    answers: BTreeMap<String, Value>,
}

impl Mail {
    pub fn requested_from(&self, me: &str) -> bool {
        self.requests.values().any(|request| request.machine == me)
    }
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
    let mut mail = Mail::read(root)?;
    if !mail.requests.contains_key(&key) {
        // 后续读同一张卡时只同步本次所需的详情，避免长期刷新已经看完的旧日志。
        if matches!(request.operation, Operation::Read { .. }) {
            mail.requests.retain(|_, old| {
                old.card != request.card || !matches!(old.operation, Operation::Read { .. })
            });
        }
        mail.requests.insert(key.clone(), request);
        mail.save(root)?;
    }
    Ok(key)
}

pub fn answer<'a>(cards: &'a Cards, machine: &str, key: &str) -> Option<&'a Value> {
    cards.mail.get(machine)?.answers.get(key)
}

pub fn observe(cards: &Cards, card: &Card, row: &mut Value) {
    for (key, request) in &cards.outgoing.requests {
        if request.card != card.id || matches!(request.operation, Operation::Read { .. }) {
            continue;
        }
        let reply = answer(cards, &request.machine, key);
        row["operations"][key] =
            json!({"request":request,"pending":reply.is_none(),"response":reply});
    }
}

/// 在写锁内消费发给这台机器的请求。只由当前执行者写状态，移交要等派工进程退出。
pub fn receive(
    git: &Git,
    work: &Path,
    root: &Path,
    cards: &mut Cards,
    me: &str,
    history: &History,
) -> Result<()> {
    let mut local = Mail::read(root)?;
    let mut answers = BTreeMap::new();
    for mail in cards.mail.values() {
        for (key, request) in &mail.requests {
            if request.machine != me {
                continue;
            }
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
            let result = match apply(git, work, root, card, history, me, request) {
                Ok(value) => value,
                Err(e) if e.is_code("running") => continue,
                Err(e) => json!({"ok":false,"error":e.code,"message":e.message}),
            };
            answers.insert(key.to_owned(), result);
        }
    }
    if answers != local.answers {
        local.answers = answers;
        local.save(root)?;
    }
    Ok(())
}

fn apply(
    git: &Git,
    work: &Path,
    root: &Path,
    card: &mut Card,
    history: &History,
    me: &str,
    request: &Request,
) -> Result<Value> {
    if card.generation != request.generation || card.plan.on.is_some() {
        return err("moved", "执行机器已经更换");
    }
    if let Operation::Read { full, log, recent } = &request.operation {
        return read(work, history, card, *full, *log, *recent);
    }
    if card.closed() {
        return err("closed", "任务已经结束");
    }
    if card.ordered_at() != request.order && !matches!(request.operation, Operation::Move { .. }) {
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
            if !card.paused() {
                return err("not_stopped", "这张卡没有暂停");
            }
            card.resume(say.clone());
        }
        Operation::Move { on } => {
            handoff::require_drafts(work, me, on)?;
            if card.active() && handoff::running(git, card)? {
                card.pause(Pause::Stopped, card.result.clone());
                card.save(root)?;
                return err("running", "请等原执行者停下再交接");
            }
            handoff::pass(git, history, card, on.clone())?;
        }
        Operation::Read { .. } => unreachable!(),
    }
    card.save(root)?;
    Ok(json!({"ok":true,"state":card.label(),"generation":card.generation}))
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
