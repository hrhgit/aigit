//! 以卡号查实际会话和接单机器。远端操作和按需取数使用同一份任务卡同步。
use crate::{
    Action,
    card::{Card, Cards},
    facts, handoff,
    history::History,
    relay::{self, Operation},
    target,
};
use aigit_plugin_kit::{Error, Global, Result, aigit, center, err, fsutil, git::Git};
use serde_json::{Value, json};
use std::path::Path;

pub fn say(
    global: &Global,
    work: &Path,
    cards: &Cards,
    history: &History,
    id: &str,
    text: &str,
) -> Result<()> {
    let worker = cards.worker(&cards.items[cards.find(id)?]);
    let agent = if worker.machine.is_none() {
        history.worker(worker)
    } else {
        worker.agent.clone()
    };
    let Some((_, session)) = agent.as_deref().and_then(|a| a.split_once('/')) else {
        return err("no_session", "还没有查到做这张卡的会话");
    };
    let response = if let Some(machine) = &worker.machine {
        center::command_json(
            work,
            &[
                "message",
                "send",
                machine,
                text,
                "--to-agent",
                agent.as_deref().unwrap(),
            ],
        )?
    } else {
        let key = format!(
            "card-{}-{:016x}",
            worker.id,
            getrandom::u64().map_err(|e| Error::new("random", e.to_string()))?
        );
        center::command_json(
            Path::new(&worker.dir),
            &[
                "agent", "tell", "--to", session, "--text", text, "--todo", "--key", &key,
            ],
        )?
    };
    let answer = json!({"ok":true,"card":worker.id,"machine":worker.machine,"agent":agent,"delivery":response});
    global.say(&answer, &answer);
    Ok(())
}

pub fn details(
    git: &Git,
    work: &Path,
    cards: &Cards,
    history: &History,
    worker: &Card,
    request: Operation,
    row: &mut Value,
) -> Result<()> {
    let Operation::Read {
        full,
        log,
        mut recent,
    } = request
    else {
        unreachable!()
    };
    if !full && !log && recent.is_none() {
        return Ok(());
    }
    let data = if let Some(machine) = worker.machine.as_ref().or(worker.plan.on.as_ref()) {
        if let Some(last) = recent
            && let Some((agent, session)) = worker.agent.as_deref().and_then(|a| a.split_once('/'))
            && let Some((true, reply)) = aigit::json(
                work,
                &[
                    "message",
                    "recent",
                    agent,
                    session,
                    "--on",
                    machine,
                    "--last",
                    &last.to_string(),
                    "--json",
                ],
            )
            && reply["recent"].is_array()
        {
            row["recent"] = reply["recent"].clone();
            row["snapshot_at"] = reply["snapshot_at"].clone();
            recent = None;
        }
        if !full && !log && recent.is_none() {
            return Ok(());
        }
        let root = git.data_dir.join("card");
        let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
        let key = relay::queue(
            &root,
            worker,
            machine,
            Operation::Read { full, log, recent },
        )?;
        row["details_request"] = json!(key);
        let Some(answer) = relay::answer(cards, machine, &key) else {
            // 只发布请求，下一轮同步提供答复。发布时在锁内重读，避免覆盖期间发生的写入。
            let mut fresh = Cards::load(&root)?;
            facts::load(&root, &mut fresh)?;
            history.collect(git, work, &mut fresh)?;
            facts::publish(git, &fresh, history)?;
            row["details_pending"] = json!(true);
            return Ok(());
        };
        row["details_pending"] = json!(false);
        if answer["ok"] != true {
            row["details_error"] = answer.clone();
            return Ok(());
        }
        answer.clone()
    } else {
        relay::read(work, history, worker, full, log, recent)?
    };
    if let Some(fields) = data.as_object() {
        for (key, value) in fields {
            if key != "ok" {
                row[key] = value.clone();
            }
        }
    }
    Ok(())
}

/// 给别的机器上的卡发指令。发卡、接单两端的停续沿用原有同步顺序。
pub fn route(
    global: &Global,
    git: &Git,
    work: &Path,
    cards: &mut Cards,
    history: &History,
    action: &Action,
    note: Option<&str>,
) -> Result<bool> {
    let (id, operation) = match action {
        Action::Stop {
            id: Some(id),
            blocked,
        } => (
            id,
            Operation::Stop {
                blocked: blocked.clone(),
            },
        ),
        Action::Continue { id, say } => (id, Operation::Resume { say: say.clone() }),
        Action::Move { id, on } => (id, Operation::Move { on: on.clone() }),
        _ => return Ok(false),
    };
    let index = cards.find(id)?;
    let card = &cards.items[index];
    let worker = cards.worker(card);
    if !matches!(operation, Operation::Move { .. })
        && card.machine.is_none()
        && worker.generation == card.generation
    {
        return Ok(false);
    }
    if worker.closed() || card.closed() {
        return err("closed", "任务卡已关闭");
    }
    let root = git.data_dir.join("card");
    let remote = worker.plan.on.as_ref().or(worker.machine.as_ref());
    if let Operation::Move { on } = &operation {
        if worker.plan.to.is_none() {
            return err("not_dispatched", "只能移交派工卡");
        }
        if remote == Some(on)
            || (remote.is_none() && on == &center::request(work, &json!({"op":"main"}))?["machine"])
        {
            return err("same_machine", "已经在这台机器上");
        }
    }
    let mut reply = if let Some(machine) = remote {
        let key = relay::queue(&root, worker, machine, operation)?;
        let response = relay::answer(cards, machine, &key);
        json!({"ok":true,"card":card.public(),"machine":machine,"request":key,"pending":response.is_none(),"response":response})
    } else if let Operation::Move { on } = operation {
        history.collect(git, work, cards)?;
        let card = &mut cards.items[index];
        handoff::pass(git, history, card, on)?;
        card.save(&root)?;
        json!({"ok":true,"card":card.public(),"pending":true})
    } else {
        return Ok(false);
    };
    let mut refreshed = Cards::load(&root)?;
    facts::load(&root, &mut refreshed)?;
    history.collect(git, work, &mut refreshed)?;
    facts::publish(git, &refreshed, history)?;
    if let Some(note) = note {
        reply["note"] = json!(note);
    }
    global.say(&reply, &reply);
    Ok(true)
}

pub fn prepare_move(root: &Path, work: &Path, id: &str, on: &mut String) -> Result<Option<String>> {
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    let worker = cards.worker(&cards.items[cards.find(id)?]);
    if worker.closed() || worker.plan.to.is_none() {
        return err("not_dispatched", "只能交接未关闭的派工卡");
    }
    let mut plan = worker.plan.clone();
    plan.on = Some(on.clone());
    let note = target::vet(work, &mut plan)?;
    let me = center::request(work, &json!({"op":"main"}))?["machine"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    *on = target::machine(work, plan.on.as_deref().unwrap())?.unwrap_or_else(|| me.clone());
    let from = worker
        .plan
        .on
        .as_ref()
        .or(worker.machine.as_ref())
        .unwrap_or(&me);
    if from == on {
        return err("same_machine", "已经在这台机器上");
    }
    handoff::require_drafts(work, from, on)?;
    if worker.here() && worker.active() {
        center::command_json(work, &["card", "stop", id])?;
    }
    Ok(note)
}
