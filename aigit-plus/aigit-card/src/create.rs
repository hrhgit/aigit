//! 开新卡。新卡可以接替一张还没结束的旧卡，旧卡同时关闭并记下新卡号。
use crate::{
    assign,
    card::{Card, Cards, Plan},
    changes::{self, Caller},
    relay::Operation,
    state::{Close, State},
};
use aigit_plugin_kit::{
    Error, Result, err,
    git::{self, Git},
    now, short_id,
};
use std::path::Path;

/// 目标超过这么多字就提示把步骤挪走，只提示，不拦。
const GOAL_CHARS: usize = 120;

pub struct New {
    pub plan: Plan,
    pub by: Option<String>,
    pub replaces: Option<String>,
    pub append: Option<String>,
}

/// 网页发卡只有一个输入框，提示了也没处挪，那里不提示。
pub fn goal_hint(plan: &Plan, by: Option<&str>) -> Option<String> {
    let goal = plan.goal.as_deref()?.trim();
    (by.is_none() && (goal.contains('\n') || goal.chars().count() > GOAL_CHARS)).then(|| {
        "目标只写一行就够，列表和提醒里只显示第一行。步骤和背景放 --plan，怎样算做完放 --done-when，可以用 aigit card edit 挪过去".into()
    })
}

/// 返回新卡的位置和要告诉写卡人的话。
pub fn write(
    git: &Git,
    root: &Path,
    cards: &mut Cards,
    new: New,
    agent: Option<String>,
    work: &Path,
) -> Result<(usize, Option<String>)> {
    let New {
        mut plan,
        by,
        replaces,
        append,
    } = new;
    if plan.goal.is_none() {
        return err("usage", "需要 --goal");
    }
    crate::references(cards, &mut plan)?;
    if let Some(id) = append {
        crate::append::prepare(cards, &id, &mut plan)?;
    }
    assign::check(git, work, &mut plan)?;
    let dir = &*work.to_string_lossy();
    // 旧卡关不了就不开新卡。
    let old = match replaces {
        Some(id) => Some(replaceable(cards, &id)?),
        None => None,
    };
    let id = cards.id()?;
    let main = git.ok(&["rev-parse", git::MAIN_REF])?;
    let card = if plan.to.is_some() {
        let mut card = Card::queue(id.clone(), plan, by.or(agent.clone()), main);
        card.by_dir = Some(dir.into());
        card
    } else {
        // 写过结果的卡不算被换掉，留着等落地后照常关闭。
        let current = cards
            .current(agent.as_deref(), dir)
            .filter(|&index| Some(&cards.items[index].id) != old.as_ref())
            .filter(|&index| !cards.items[index].awaiting_landing());
        let mut card = Card::new(id.clone(), plan, agent.clone(), dir.into(), main, now());
        if !card.plan.after.is_empty() {
            card.state = State::Waiting;
        }
        if let Some(index) = current {
            let previous = &mut cards.items[index];
            previous.finish(Close::Replaced, None, vec![], vec![]);
            previous.replaced_by = Some(id.clone());
            previous.save(root)?;
        }
        card
    };
    card.save(root)?;
    cards.items.insert(0, card);
    let note = match old {
        Some(old) => close(git, root, cards, &old, &id, agent.as_deref(), work)?,
        None => None,
    };
    cards.invalidate_collected();
    Ok((0, note))
}

fn replaceable(cards: &Cards, id: &str) -> Result<String> {
    let card = &cards.items[cards.find(id)?];
    let worker = cards.worker(card);
    crate::actions::require_worker(worker)?;
    if card.closed() || worker.closed() {
        return err(
            "closed",
            format!("任务卡 {} 已经结束，接着它做请用 --follows", card.id),
        );
    }
    Ok(card.id.clone())
}

/// 旧卡在别的机器上时和其他改卡操作一样，发给执行机去关。
fn close(
    git: &Git,
    root: &Path,
    cards: &mut Cards,
    old: &str,
    new: &str,
    agent: Option<&str>,
    work: &Path,
) -> Result<Option<String>> {
    let operation = Operation::Drop {
        result: None,
        replaced_by: Some(new.to_owned()),
    };
    let index = cards.find(old)?;
    let mut outbox = std::mem::take(&mut cards.outgoing);
    let worker = cards.worker(&cards.items[index]);
    let remote = worker.plan.on.as_ref().or(worker.machine.as_ref()).cloned();
    let queued = match &remote {
        Some(machine) => outbox
            .queue(worker, machine, operation.clone())
            .and_then(|_| outbox.save(root)),
        None => Ok(()),
    };
    cards.outgoing = outbox;
    queued?;
    if let Some(machine) = remote {
        return Ok(Some(format!(
            "关闭旧卡 {old} 的请求已发往 {}，尚未生效，用 aigit card show {old} 查看",
            short_id(&machine)
        )));
    }
    let index = cards
        .items
        .iter()
        .position(|card| card.id == old && card.machine.is_none())
        .ok_or_else(|| Error::new("not_found", format!("本机没有任务卡 {old}")))?;
    let mut next = cards.items[index].clone();
    let dir = work.to_string_lossy();
    let caller = Caller {
        execution: None,
        dir: &dir,
        agent,
        explicit: true,
    };
    changes::apply(git, work, cards, &mut next, operation, Some(caller))?;
    next.save(root)?;
    cards.items[index] = next;
    Ok(Some(format!("旧卡 {old} 已关闭，由这张接替")))
}
