//! 排队时只记前一张卡。原会话和目录到认领时才属于新卡。
use crate::{
    actions,
    card::{Card, Cards, Plan},
    dispatch,
};
use aigit_plugin_kit::{Error, Result, err, fsutil};
use std::path::Path;

impl Card {
    pub fn pending_append(&self) -> bool {
        self.plan.append.is_some() && self.dir.is_empty()
    }
}

fn check_session(card: &Card) -> Result<()> {
    let session = card
        .agent
        .as_deref()
        .and_then(|agent| agent.split_once('/'));
    if card.dir.is_empty()
        || !session.is_some_and(|(host, id)| {
            Some(host) == card.plan.to.as_deref() && !id.trim().is_empty()
        })
    {
        return err(
            "no_session",
            format!("任务卡 {} 没有可续做的原会话或工作目录", card.id),
        );
    }
    Ok(())
}

pub fn prepare(cards: &Cards, id: &str, plan: &mut Plan) -> Result<()> {
    let mut previous = cards.worker(&cards.items[cards.find(id)?]);
    if previous.plan.to.is_none() {
        return err(
            "not_dispatched",
            "只能追加到派工卡，请指定一张派出去的任务卡",
        );
    }
    if previous.closed() && !previous.done() {
        return err("closed", "原卡已被放弃或替换，无法追加任务");
    }
    actions::require_worker(previous)?;
    if previous.done() && previous.plan.on.is_none() {
        check_session(previous)?;
    }
    // 同一张卡连续追加时，在写锁内找到队尾，避免多张卡同时开工。
    let mut next = std::collections::HashMap::new();
    for card in &cards.items {
        if let Some(parent) = &card.plan.append
            && (!card.closed() || card.done())
            && cards.visible(card)
        {
            next.insert(parent, card);
        }
    }
    while let Some(child) = next.remove(&previous.id) {
        previous = cards.worker(child);
        actions::require_worker(previous)?;
    }
    plan.to = previous.plan.to.clone();
    plan.on = previous
        .plan
        .on
        .clone()
        .or_else(|| previous.machine.clone());
    // 旧接单程序会忽略 append，随后按普通派工新开一个会话。
    if let Some(machine) = &plan.on
        && !cards.append_workers.contains(machine)
    {
        return err(
            "unsupported",
            "执行机尚未声明支持原会话追加，请更新任务卡和派工插件并同步",
        );
    }
    plan.model = previous.plan.model.clone();
    plan.effort = previous.plan.effort.clone();
    plan.speed = previous.plan.speed.clone();
    plan.append = Some(previous.id.clone());
    if !plan.after.contains(&previous.id) {
        plan.after.push(previous.id.clone());
    }
    Ok(())
}

pub fn source<'a>(cards: &'a Cards, card: &Card) -> Result<&'a Card> {
    let id = card
        .plan
        .append
        .as_deref()
        .ok_or_else(|| Error::new("usage", "缺少前一张卡"))?;
    let previous = cards.worker(&cards.items[cards.find(id)?]);
    if !previous.here() || !previous.done() || previous.plan.to != card.plan.to {
        return err(
            "no_session",
            format!("任务卡 {id} 的原会话已变更，请按当前执行机重新追加"),
        );
    }
    check_session(previous)?;
    Ok(previous)
}

pub fn claim(cards: &mut Cards, index: usize, dir: &Path) -> Result<()> {
    let previous = source(cards, &cards.items[index])?;
    if !fsutil::same_dir(Path::new(&previous.dir), dir) {
        return err("dir", "追加任务要使用原工作目录");
    }
    let agent = previous.agent.clone();
    dispatch::prepare_dir(cards, dir, true, "busy")?;
    let card = &mut cards.items[index];
    card.agent = agent;
    card.resume_only = true;
    Ok(())
}
