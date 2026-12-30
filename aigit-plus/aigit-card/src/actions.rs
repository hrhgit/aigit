//! 以卡号查实际会话和接单机器。远端操作和按需取数使用同一份任务卡同步。
use crate::{
    Action, assign,
    card::{Card, Cards},
    facts, handoff,
    history::History,
    relay::{self, Operation},
    target,
};
use aigit_plugin_kit::{
    Error, Global, Result, aigit, center, err,
    fsutil::{self, FileLock},
    git::Git,
};
use serde_json::{Value, json};
use std::path::Path;

pub fn say(
    global: &Global,
    git: &Git,
    work: &Path,
    cards: &Cards,
    history: &History,
    id: &str,
    text: &str,
) -> Result<()> {
    let worker = cards.worker(&cards.items[cards.find(id)?]);
    require_worker(worker)?;
    let agent = if worker.machine.is_none() {
        history.worker(worker)
    } else {
        worker.agent.clone()
    };
    let Some((host, session)) = agent.as_deref().and_then(|a| a.split_once('/')) else {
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
    } else if worker.here() && worker.active() {
        crate::steer::interrupt(git, work, worker, agent.as_deref().unwrap(), text, None)?
    } else if worker.here() {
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
    } else {
        center::command_json(
            Path::new(&worker.dir),
            &["agent", "steer", host, session, "--text", text, "--json"],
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
    if worker.unavailable || !full && !log && recent.is_none() {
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
            history.invalidate_changes();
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

/// 按实际执行者路由。一次命令只保存一次发件箱、发布一份快照。
#[allow(clippy::too_many_arguments)]
pub fn route(
    global: &Global,
    git: &Git,
    work: &Path,
    cards: &mut Cards,
    history: &History,
    action: &Action,
    note: Option<&str>,
    lock: &mut Option<FileLock>,
) -> Result<bool> {
    let Some((Some(id), mut operation)) = action.operation() else {
        return Ok(false);
    };
    let also = match action {
        Action::Edit { also, .. } => also.as_slice(),
        _ => &[],
    };
    let mut targets = Vec::new();
    let mut local = Vec::new();
    for id in std::iter::once(id).chain(also.iter().map(String::as_str)) {
        let index = cards.find(id)?;
        let card = &cards.items[index];
        let worker = cards.worker(card);
        require_worker(worker)?;
        if worker.closed() || card.closed() {
            return err("closed", "任务卡已关闭");
        }
        let remote = worker.plan.on.as_ref().or(worker.machine.as_ref());
        if let Some(machine) = remote {
            targets.push((index, machine.clone()));
        } else {
            local.push(index);
        }
    }
    let moving = matches!(operation, Operation::Move { .. });
    if !moving && targets.is_empty() && also.is_empty() {
        return Ok(false);
    }
    let root = git.data_dir.join("card");
    if let Operation::Edit { plan } = &mut operation {
        crate::references(cards, plan)?;
    }
    if moving && !local.is_empty() {
        let me = center::request(work, &json!({"op":"main"}))?["machine"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        targets.push((local.pop().unwrap(), me));
    }
    history.collect(git, work, cards)?;
    let mut replies = Vec::new();
    let mut dirty = false;
    let mut outbox = std::mem::take(&mut cards.outgoing);
    for (index, machine) in targets {
        let card = &cards.items[index];
        let worker = cards.worker(card);
        let (key, added) = outbox.queue(worker, &machine, operation.clone())?;
        dirty |= added;
        let mut reply = json!({"ok":true,"card":card.public(),"machine":machine,"request":key});
        let response = relay::answer(cards, &machine, &key);
        reply["pending"] = json!(response.is_none());
        reply["response"] = json!(response);
        replies.push(reply);
    }
    if dirty {
        outbox.save(&root)?;
    }
    cards.outgoing = outbox;
    for index in local {
        let mut next = cards.items[index].clone();
        let result = crate::changes::apply(git, work, cards, &mut next, operation.clone(), None);
        match result {
            Ok(note) => {
                next.save(&root)?;
                replies.push(json!({"ok":true,"card":next.public(),"pending":false,"note":note}));
                cards.items[index] = next;
            }
            Err(error) => replies.push(
                json!({"ok":false,"card":next.public(),"error":error.code,"message":error.message}),
            ),
        }
    }
    let local_move = moving && cards.worker(&cards.items[cards.find(id)?]).here();
    if local_move {
        let machine = replies[0]["machine"].as_str().unwrap().to_owned();
        relay::receive(git, work, &root, cards, &machine, history)?;
        let reply = &mut replies[0];
        reply["card"] = cards.items[cards.find(id)?].public();
        let response = relay::settled_answer(cards, reply["request"].as_str().unwrap());
        reply["pending"] = json!(response.is_none());
        reply["response"] = json!(response);
    }
    if !also.is_empty() {
        cards.settle(&root, Some(history))?;
    }
    facts::publish(git, cards, history)?;
    lock.take();
    if local_move || !also.is_empty() {
        assign::notify(git, work, cards, &[])?;
    }
    if !also.is_empty() {
        let pending = replies.iter().filter(|r| r["pending"] == true).count();
        let failed = replies.iter().filter(|r| r["ok"] == false).count();
        let text = format!(
            "共 {} 张卡，{pending} 张已转发、尚未生效，{failed} 张失败",
            replies.len()
        );
        global.say(json!({"ok":failed == 0,"operations":replies}), text);
        return Ok(true);
    }
    let mut reply = replies.pop().unwrap();
    if let Some(note) = note {
        reply["note"] = json!(note);
    }
    let text = if reply["pending"] == true {
        format!(
            "任务卡 {} 的请求已发往 {}，尚未生效，等对方答复后用 aigit card show {} 查看",
            reply["card"]["id"].as_str().unwrap(),
            aigit_plugin_kit::short_id(reply["machine"].as_str().unwrap()),
            id
        )
    } else if reply["response"]["ok"] == false {
        return err(
            reply["response"]["error"]
                .as_str()
                .unwrap_or("handoff")
                .to_owned(),
            reply["response"]["message"]
                .as_str()
                .unwrap_or("操作失败")
                .to_owned(),
        );
    } else {
        format!("任务卡 {id} 已处理")
    };
    global.say(&reply, text);
    Ok(true)
}

pub fn prepare_move(
    root: &Path,
    work: &Path,
    id: &str,
    on: &mut String,
    destination: &crate::launch::Destination,
) -> Result<Option<String>> {
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    let worker = cards.worker(&cards.items[cards.find(id)?]);
    require_worker(worker)?;
    if worker.closed() || worker.plan.to.is_none() {
        return err("not_dispatched", "只能交接未关闭的派工卡");
    }
    let mut plan = worker.plan.clone();
    destination.apply(&mut plan);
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
        return err("same_machine", "已经在这台机器上，交接请选择另一台机器");
    }
    handoff::require_drafts(work, from, on)?;
    Ok(note)
}

pub fn require_worker(worker: &Card) -> Result<()> {
    if worker.unavailable {
        return err(
            "worker_unavailable",
            "当前执行机的任务卡事实暂缺，等同步后再操作",
        );
    }
    Ok(())
}
