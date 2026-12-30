//! 派出去的卡：交给谁、在哪台机器、什么时候能开工。启动 agent 由登记了 `ready` 的插件做。

use crate::{
    card::{Card, Cards, Plan},
    facts,
    history::History,
    state::{Close, Pause, State},
};
use aigit_plugin_kit::{
    Error, Result, aigit, center, err, fsutil,
    git::{self, Git},
    now,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

const READY: &str = r"^aigit-card\.ready\.";

/// 核对派工的几项，把 `--on` 换成机器号。写的就是本机时清掉，按本机的卡处理。
pub fn check(git: &Git, work: &Path, plan: &mut Plan) -> Result<()> {
    if plan.to.is_none() {
        if plan.model.is_some()
            || plan.effort.is_some()
            || plan.speed.is_some()
            || plan.on.is_some()
        {
            return err("usage", "--model、--effort、--speed、--on 要和 --to 一起用");
        }
        return Ok(());
    }
    if plan.model.is_none() || plan.effort.is_none() {
        return err("usage", "派出去的卡要写明 --model 和 --effort");
    }
    if let Some(name) = plan.on.take() {
        plan.on = crate::target::machine(work, &name)?;
    }
    if plan.on.is_none() && listeners(git)?.is_empty() {
        return err(
            "no_dispatcher",
            "本机没有登记派工插件，先运行 aigit dispatch install",
        );
    }
    Ok(())
}

fn listeners(git: &Git) -> Result<Vec<String>> {
    Ok(git
        .config_regexp(READY)?
        .into_iter()
        .filter(|(_, version)| version == "v1")
        .filter_map(|(key, _)| key.rsplit('.').next().map(str::to_owned))
        .collect())
}

/// 该有 agent 在本机做的卡：要等的都做完了的，和已经开工还没收场的。后一种在跑不在跑这里不知道，
/// 由派工插件核对，中断了就接着做。
fn ready<'a>(git: &Git, cards: &'a Cards) -> Result<Vec<&'a str>> {
    let mut ids = Vec::new();
    for card in cards.items.iter().filter(|c| cards.dispatch_wanted(c)) {
        if card.active() || crate::handoff::objects_ready(git, card)? {
            ids.push(card.id.as_str());
        }
    }
    Ok(ids)
}

/// 给宿主的消息开新卡，给已派出会话的消息沿用原目录和会话。
/// 在写锁内按收件人和消息号去重，回包丢失后重试也只会开一张卡。
pub fn follow_up(
    git: &Git,
    work: &Path,
    root: &Path,
    agent: &str,
    key: Option<&str>,
    text: &str,
    steer: bool,
) -> Result<Value> {
    fs::create_dir_all(root)?;
    let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    let resume = agent.contains('/');
    if steer && resume {
        if let Some(key) = key
            && let Some(card) = cards.items.iter().find(|c| {
                c.agent.as_deref() == Some(agent)
                    && (c.message.as_deref() == Some(key)
                        || c.relay_results.contains_key(&crate::steer::receipt(key)))
            })
        {
            return Ok(json!({"ok":true,"card":card.id}));
        }
        // 先找当前执行者，已结束的同会话旧卡不能抢走这句话。
        let history = std::cell::LazyCell::new(|| History::read(git, work));
        if let Some(card) = cards.items.iter().find(|c| {
            c.here()
                && c.active()
                && (c.agent.as_deref() == Some(agent)
                    || c.agent.is_none() && history.worker(c).as_deref() == Some(agent))
        }) {
            drop(lock);
            return crate::steer::interrupt(git, work, card, agent, text, key);
        }
        if key.is_none() {
            return Ok(json!({"ok":true,"card":null}));
        }
    }
    let Some(key) = key else {
        return err("usage", "追加消息需要 --key");
    };
    let id = if let Some(card) = cards.items.iter().find(|c| {
        let recipient = if resume { &c.agent } else { &c.plan.to };
        c.message.as_deref() == Some(key) && recipient.as_deref() == Some(agent)
    }) {
        card.id.clone()
    } else {
        let id = cards.id()?;
        let plan = Plan {
            goal: Some(text.into()),
            to: Some(agent.into()),
            ..Plan::default()
        };
        let mut card = if resume {
            let Some(previous) = cards
                .items
                .iter()
                .find(|c| c.agent.as_deref() == Some(agent) && c.here() && c.done())
            else {
                return Ok(json!({"ok":true,"card":null}));
            };
            let plan = Plan {
                to: previous.plan.to.clone(),
                model: previous.plan.model.clone(),
                effort: previous.plan.effort.clone(),
                speed: previous.plan.speed.clone(),
                bounds: previous.plan.bounds.clone(),
                ..plan
            };
            let mut follow = Card::queue(id.clone(), plan, None, previous.main.clone());
            follow.agent = previous.agent.clone();
            follow.dir = previous.dir.clone();
            follow
        } else {
            let main = git.ok(&["rev-parse", git::MAIN_REF])?;
            Card::queue(id.clone(), plan, None, main)
        };
        card.message = Some(key.into());
        card.save(root)?;
        cards.items.push(card);
        id
    };
    drop(lock);
    notify_ready(git, work, &cards, &[])?;
    Ok(json!({"ok":true,"card":id}))
}

/// 把该做的和该停的告诉登记的插件。每次给出全部，已经在做、已经停下的由对方跳过。
/// `dropped` 是刚放弃的，还在做的话也要停。
pub fn notify(git: &Git, work: &Path, cards: &Cards, dropped: &[String]) -> Result<Vec<Value>> {
    for card in cards
        .items
        .iter()
        .filter(|c| c.machine.is_none() && c.active() && c.edit_pending)
    {
        crate::changes::notify(git, card);
    }
    let sessions = std::cell::LazyCell::new(|| {
        center::command_json(work, &["agent", "status", "--summary", "--json"])
    });
    for card in cards
        .items
        .iter()
        .filter(|c| c.report_pending && c.machine.is_none())
    {
        if let Err(error) = report(git, &sessions, cards, card) {
            aigit_plugin_kit::warn!(
                code = error.code,
                "任务卡 {} 的结果待重试：{error}",
                card.id
            );
        }
    }
    notify_ready(git, work, cards, dropped)
}

fn notify_ready(git: &Git, work: &Path, cards: &Cards, dropped: &[String]) -> Result<Vec<Value>> {
    let ids = ready(git, cards)?;
    let stopped = cards
        .items
        .iter()
        .filter(|c| c.here() && c.state == State::Paused(Pause::Stopped));
    let stop: Vec<_> = stopped.map(|c| &c.id).chain(dropped).collect();
    if ids.is_empty() && stop.is_empty() {
        return Ok(vec![]);
    }
    send_ready(git, work, &ids, &stop)
}

pub fn send_ready(git: &Git, work: &Path, ids: &[&str], stop: &[&String]) -> Result<Vec<Value>> {
    let input = json!({"protocol":1,"cards":ids,"stop":stop}).to_string();
    let mut told = vec![];
    for name in listeners(git)? {
        let out = aigit::run(
            work,
            &[&name, "cards-ready", "--json"],
            Some(input.as_bytes()),
        );
        let answer = out
            .as_ref()
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
            .unwrap_or_default();
        let ok = out.is_some_and(|o| o.status.success()) && answer["ok"] == true;
        if !ok {
            aigit_plugin_kit::warn!("派工插件 {name} 没有接下任务卡：{}", answer["message"]);
        }
        told.push(json!({"name":name,"ok":ok,"error":answer["error"],"message":answer["message"]}));
    }
    Ok(told)
}

/// 收到别的机器的卡以后：指定给本机的接过来，派出去的对上那边的进展。
pub fn exchange(git: &Git, work: &Path, root: &Path, me: &str) -> Result<()> {
    let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    let mut dirty = adopt(git, root, &mut cards, me)?;
    let mut history = None;
    let dropped = if cards.mail.values().any(|mail| mail.requested_from(me))
        || cards.outgoing.needs_receive(me)
        || cards
            .items
            .iter()
            .any(|card| card.machine.is_none() && card.moving.is_some())
    {
        let h = History::read(git, work);
        h.collect(git, work, &mut cards)?;
        let (dropped, relay_changed) = crate::relay::receive(git, work, root, &mut cards, me, &h)?;
        dirty |= relay_changed;
        if relay_changed && adopt(git, root, &mut cards, me)? {
            h.invalidate_changes();
            h.collect(git, work, &mut cards)?;
        }
        history = Some(h);
        dropped
    } else {
        dirty |= crate::relay::acknowledge(root, &mut cards)?;
        vec![]
    };
    dirty |= follow(root, &mut cards)?;
    dirty |= cards.settle(root, history.as_ref())?;
    if dirty {
        let h = match history {
            Some(h) => h,
            None => {
                let h = History::read(git, work);
                h.collect(git, work, &mut cards)?;
                h
            }
        };
        if let Err(error) = facts::publish(git, &cards, &h) {
            aigit_plugin_kit::warn!(code = error.code, "更新任务卡事实失败：{error}");
        }
    }
    drop(lock);
    notify(git, work, &cards, &dropped)?;
    Ok(())
}

/// 接单方沿用原卡号，保留卡上全部内容，只重设本机执行字段。
fn adopt(git: &Git, root: &Path, cards: &mut Cards, me: &str) -> Result<bool> {
    let mut incoming: std::collections::BTreeMap<String, Card> = std::collections::BTreeMap::new();
    for card in &cards.items {
        let taken = |c: &Card| {
            c.machine.is_none()
                && ((c.id == card.id && c.generation >= card.generation)
                    || c.plan.follows.as_ref() == Some(&card.id))
        };
        if card.machine.is_some()
            && !card.unavailable
            && std::ptr::eq(cards.worker(card), card)
            && card.waiting()
            && card.plan.on.as_deref() == Some(me)
            && !cards.items.iter().any(taken)
        {
            match incoming.get(&card.id) {
                Some(prev) if prev.generation >= card.generation => {}
                _ => {
                    incoming.insert(card.id.clone(), card.clone());
                }
            }
        }
    }
    let mut changed = false;
    for source_card in incoming.into_values() {
        let main = git.ok(&["rev-parse", git::MAIN_REF])?;
        let mut card = source_card.adopt_for_local(source_card.machine.clone(), main);
        if let Some(old) = cards
            .items
            .iter_mut()
            .find(|c| c.machine.is_none() && c.id == card.id)
        {
            if old.moving.is_some()
                || old.closed()
                || (old.plan.on.is_none() && !crate::handoff::progress::rejected(old))
            {
                continue;
            }
            card.by_dir = old.by_dir.clone();
            card.relay_results = std::mem::take(&mut old.relay_results);
            card.handoff_receipts = std::mem::take(&mut old.handoff_receipts);
            card.save(root)?;
            *old = card;
            changed = true;
        } else {
            card.save(root)?;
            cards.items.push(card);
            changed = true;
        }
    }
    Ok(changed)
}

pub fn follow(root: &Path, cards: &mut Cards) -> Result<bool> {
    let mut changed = false;
    for i in 0..cards.items.len() {
        let card = &cards.items[i];
        if card.machine.is_some() || card.plan.on.is_none() || card.moving.is_some() {
            continue;
        }
        let there = cards.worker(card);
        if card.closed() {
            let delivery = card.delivery_for(there);
            if card.handoff.is_some() || delivery != card.delivery {
                cards.items[i].delivery = delivery;
                cards.items[i].handoff = None;
                cards.items[i].save(root)?;
                changed = true;
            }
            continue;
        }
        if std::ptr::eq(card, there) {
            continue;
        };
        let taken_over =
            there.generation > card.generation || !there.waiting() || !there.dir.is_empty();
        let clear_handoff = card.handoff.is_some() && taken_over;
        let stale_peer = there.generation < card.generation
            || (there.generation == card.generation && there.ordered_at() < card.ordered_at());
        let same = there.state == card.state
            && there.result == card.result
            && there.order == card.order
            && there.wait == card.wait
            && there.start == card.start
            && there.end == card.end
            && there.lessons == card.lessons
            && there.left == card.left
            && there.replaced_by == card.replaced_by
            && there.execution_results == card.execution_results
            && there.revision == card.revision
            && there.plan.to == card.plan.to
            && there.plan.model == card.plan.model
            && there.plan.effort == card.plan.effort
            && there.plan.speed == card.plan.speed
            && there.launch == card.launch;
        let state_unchanged = stale_peer || same;
        if state_unchanged && !clear_handoff {
            continue;
        }
        let notify_change = there.state != card.state
            || there.result != card.result
            || there.ordered_at() != card.ordered_at();
        let order = there.order.clone();
        let wait = there.wait.clone();
        let (state, start, end) = (there.state, there.start, there.end);
        let (result, lessons) = (there.result.clone(), there.lessons.clone());
        let (left, replaced_by) = (there.left.clone(), there.replaced_by.clone());
        let execution_results = there.execution_results.clone();
        let delivery = there.complete_delivery();
        let mut plan = there.plan.clone();
        plan.on = there.plan.on.clone().or_else(|| there.machine.clone());
        let revision = there.revision;
        let launch = there.launch.clone();
        let card = &mut cards.items[i];
        if clear_handoff {
            card.handoff = None;
        }
        if !state_unchanged {
            card.order = order;
            card.wait = wait;
            card.state = state;
            card.start = start;
            card.end = end;
            card.result = result;
            card.lessons = lessons;
            card.left = left;
            card.replaced_by = replaced_by;
            card.execution_results = execution_results;
            card.delivery = delivery;
            card.plan = plan;
            card.revision = revision;
            card.launch = launch;
            if notify_change {
                card.mark_report();
            }
        }
        card.save(root)?;
        changed = true;
    }
    Ok(changed)
}

fn same_report(a: &Card, b: &Card) -> bool {
    a.generation == b.generation
        && a.state == b.state
        && a.ordered_at() == b.ordered_at()
        && a.result == b.result
        && a.left == b.left
        && a.by == b.by
        && a.by_dir == b.by_dir
}

/// 送话和签收共用单卡投递锁。调 agent 时释放仓库写锁，允许它回调开卡。
fn report(git: &Git, sessions: &Result<Value>, cards: &Cards, card: &Card) -> Result<()> {
    let root = git.data_dir.join("card");
    let _delivery = fsutil::lock_exclusive(&crate::changes::delivery_lock(&root, &card.id))?;
    let current = crate::card::read(&root.join(format!("{}.json", card.id)))?;
    if !current.report_pending || !same_report(&current, card) {
        return Ok(());
    }
    send_result(sessions, cards, &current)?;
    settle_report(&root, &current)
}

fn settle_report(root: &Path, card: &Card) -> Result<()> {
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut current = crate::card::read(&root.join(format!("{}.json", card.id)))?;
    if current.report_pending && same_report(&current, card) {
        current.report_pending = false;
        current.save(root)?;
    }
    Ok(())
}

fn report_key(card: &Card) -> String {
    format!("card-{}", card.id)
}

pub fn acknowledge(root: &Path, card: &Card, agent: Option<&str>) -> Result<bool> {
    let Some((dir, _)) = card.report_target() else {
        return err("not_sender", "请在发卡机器上用发卡会话签收结果");
    };
    if card.machine.is_some() || agent != card.by.as_deref() {
        return err("not_sender", "只有发卡会话可以签收结果");
    }
    if !card.paused() && !card.closed() {
        return Ok(false);
    }
    let _delivery = fsutil::lock_exclusive(&crate::changes::delivery_lock(root, &card.id))?;
    let current = crate::card::read(&root.join(format!("{}.json", card.id)))?;
    if !same_report(&current, card) {
        return err("changed", "任务卡结果已经变化，请重新读取");
    }
    center::command_json(
        Path::new(dir),
        &["agent", "tell", "--key", &report_key(card), "--clear"],
    )?;
    if current.report_pending {
        settle_report(root, &current)?;
    }
    Ok(true)
}

fn send_result(sessions: &Result<Value>, cards: &Cards, card: &Card) -> Result<()> {
    let again = format!("。要接着做用 `aigit card continue {}`", card.id);
    let follows = format!("。要接着改就发一张带 `--follows {}` 的新卡", card.id);
    let (outcome, next) = match card.state {
        State::Closed(Close::Done) if card.agent.is_some() || card.plan.on.is_some() => (
            "做完了",
            format!(
                "。给原会话排下一件事用 `aigit card new --append {} --goal <新目标>`",
                card.id
            ),
        ),
        State::Closed(Close::Done) => ("做完了", follows),
        State::Closed(Close::Dropped) => ("被放弃了", follows),
        State::Closed(Close::Replaced) => ("被替换了", follows),
        State::Paused(Pause::Failed) => ("没做成", again),
        State::Paused(Pause::Blocked) => ("做不下去了", again),
        State::Paused(Pause::Stopped) => ("被停下了", again),
        _ => return Ok(()),
    };
    let Some((dir, session)) = card.report_target() else {
        return Ok(());
    };
    let status = sessions.as_ref().map_err(Clone::clone)?;
    let gone = status["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["dir"] == *dir && d["session"] == *session && !d["session_ended"].is_null());
    if gone
        && !cards
            .items
            .iter()
            .any(|c| c.plan.to.is_some() && c.agent == card.by)
    {
        return Ok(());
    }
    if !Path::new(dir).is_dir() {
        return Ok(());
    }
    let result: String = card
        .result
        .as_deref()
        .unwrap_or("没写结果")
        .chars()
        .take(1000)
        .collect();
    let left = if card.left.is_empty() {
        String::new()
    } else {
        let left: String = card.left.join("；").chars().take(500).collect();
        format!("\n没做完或没验证的：{left}")
    };
    let text = format!(
        "你派出去的任务卡 {id}（{goal}）{outcome}：{result}{left}\n先核对再用：`aigit card show {id}` 看改动和落地提交，加 `--recent` 看它最后怎么做的{next}。",
        id = card.id,
        goal = card.plan.headline().unwrap_or_default(),
    );
    let key = report_key(card);
    let args = [
        "agent", "tell", "--key", &key, "--to", session, "--todo", "--text", &text,
    ];
    center::command_json(Path::new(dir), &args)?;
    Ok(())
}

/// 做这张卡的会话最近的记录，由 aigit-agent 从宿主存的会话里读。
pub fn recent(work: &Path, history: &History, card: &Card, last: usize) -> Result<Value> {
    if card.machine.is_some() || card.away() {
        return err("remote", "会话在别的机器上，这里读不到它的记录");
    }
    let worker = history.worker(card);
    let Some((host, session)) = worker.as_deref().and_then(|a| a.split_once('/')) else {
        return err("no_session", "还不知道是哪个会话在做这张卡");
    };
    let last = last.to_string();
    let args = ["agent", "recent", host, session, "--last", &last, "--json"];
    let (_, answer) = aigit::json(work, &args).unwrap_or_default();
    if answer["ok"] != true {
        let why = answer["message"].as_str().unwrap_or("aigit-agent 没有回答");
        return err("recent", format!("读不到会话记录：{why}"));
    }
    Ok(answer["recent"].clone())
}

/// 派工插件认领一张排着的卡。只有一个能成，别的得到 `not_queued`。
pub fn start(
    git: &Git,
    card: &mut Card,
    dir: &str,
    log: Option<String>,
    fresh_session: bool,
) -> Result<()> {
    if card.resume_only && (fresh_session || card.agent.is_none()) {
        return err("no_session", "找不到原会话，无法按新配置续做");
    }
    let execution = getrandom::u64().map_err(|e| Error::new("random", e.to_string()))?;
    let dir = fs::canonicalize(dir)?;
    let received = match crate::handoff::restore(git, card, &dir) {
        Ok(received) => received,
        Err(error) => {
            crate::handoff::progress::claim_failed(card, &error);
            return Err(error);
        }
    };
    let incoming = crate::handoff::progress::awaiting_claim(card);
    let dir = aigit_plugin_kit::platform::normalize_windows_verbatim(&dir.to_string_lossy());
    if card.dir.is_empty() || card.message.is_some() && card.log.is_none() {
        card.main = git.ok(&["rev-parse", git::MAIN_REF])?;
        card.dir = dir;
        card.start = now();
    } else if card.dir != dir {
        return err("dir", "继续时要使用原工作目录");
    }
    card.execution = Some(format!("{execution:016x}"));
    card.launch = None;
    card.result = None;
    card.lessons.clear();
    card.left.clear();
    if fresh_session {
        card.agent = None;
    }
    if let Some(received) = received
        && let Some(transfer) = &mut card.handoff
    {
        transfer.received = Some(received);
    }
    if incoming {
        card.record_handoff(crate::handoff::progress::Receipt::Accepted);
    }
    card.state = State::Active;
    card.wait = None;
    card.log = log;
    Ok(())
}

/// 派工插件收场。agent 自己写的结果留着，没做成的原因接在后面。
pub fn end(card: &mut Card, error: Option<String>, dropped: Option<String>) {
    if !card.here() || card.closed() || card.paused() {
        return;
    }
    let failed = error.is_some();
    let abandoned = dropped.is_some();
    let parts = [card.result.take(), error.or(dropped)];
    let result = parts.into_iter().flatten().collect::<Vec<_>>().join("\n");
    let result = (!result.is_empty()).then_some(result);
    if failed {
        card.pause(Pause::Failed, result);
    } else {
        let lessons = std::mem::take(&mut card.lessons);
        let left = std::mem::take(&mut card.left);
        let reason = if abandoned {
            Close::Dropped
        } else {
            Close::Done
        };
        card.finish(reason, result, lessons, left);
    }
}
