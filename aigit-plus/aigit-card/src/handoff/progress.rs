//! 原机保存交接，接手机给出本轮的接手结论。两边均在任务卡写锁内推进。
use crate::{
    card::{Card, Cards},
    handoff,
    history::History,
    launch::Destination,
    state::{Close, Pause},
};
use aigit_plugin_kit::{Error, Result, err, git::Git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
pub struct Moving {
    pub key: String,
    on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination: Option<Destination>,
    previous: Box<Card>,
    pause_order: i64,
}

impl Moving {
    fn orders(&self, card: &Card) -> HandoffOrders {
        HandoffOrders {
            pause: self.pause_order,
            offer: card.ordered_at(),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct HandoffOrders {
    pause: i64,
    offer: i64,
}

pub fn stop_destination(card: &Card, generation: u64, order: i64) -> Option<(&str, i64)> {
    let on = card.plan.on.as_deref()?;
    let orders = match &card.moving {
        Some(moving) if moving.on == on && card.generation == moving.previous.generation + 1 => {
            moving.orders(card)
        }
        Some(_) => return None,
        // 原机可以跟到接手机更新后的指令，转送时仍用交出时的指令号。
        None => card.handoff_orders?,
    };
    ((card.generation.checked_sub(1) == Some(generation) && order == orders.pause)
        || (generation == card.generation && order == orders.offer))
        .then_some((on, orders.offer))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Receipt {
    Accepted,
    Cancelled { blocked: Option<String> },
    Dropped { result: Option<String> },
    Failed { error: String, message: String },
}

pub fn awaiting_claim(card: &Card) -> bool {
    card.handoff.is_some() && card.assigned_by.is_some() && card.dir.is_empty()
}

pub fn rejected(card: &Card) -> bool {
    awaiting_claim(card)
        && matches!(
            card.handoff_receipt(card.generation),
            Some(Receipt::Cancelled { .. } | Receipt::Dropped { .. } | Receipt::Failed { .. })
        )
}

pub fn claim_failed(card: &mut Card, error: &Error) {
    if awaiting_claim(card) && !error.is_code("handoff_waiting") {
        card.record_handoff(Receipt::Failed {
            error: error.code.to_string(),
            message: error.message.clone(),
        });
        card.pause(Pause::Failed, Some(error.message.clone()));
    }
}

pub fn stop(card: &mut Card, blocked: Option<String>) -> bool {
    if rejected(card) {
        return false;
    }
    if card.paused() && card.moving.is_none() && !awaiting_claim(card) {
        return false;
    }
    if awaiting_claim(card) {
        card.record_handoff(Receipt::Cancelled {
            blocked: blocked.clone(),
        });
    }
    if let Some(reason) = blocked {
        card.pause(Pause::Blocked, Some(reason));
    } else {
        card.pause(Pause::Stopped, card.result.clone());
    }
    true
}

pub fn drop_unclaimed(card: &mut Card, result: Option<String>) {
    if awaiting_claim(card) && !rejected(card) {
        card.record_handoff(Receipt::Dropped { result });
    }
}

pub fn begin(
    root: &Path,
    card: &mut Card,
    key: &str,
    on: &str,
    destination: Option<Destination>,
) -> Result<()> {
    if card.pending_append() {
        return err("no_session", "追加卡要在原会话开工，无法单独换机");
    }
    if card.moving.is_some() || awaiting_claim(card) {
        return err("handoff_pending", "这张卡正在交接，接手确认后才能再次换机");
    }
    let mut stopped = card.clone();
    let mut previous = card.clone();
    previous.relay_results.clear();
    previous.handoff_receipts.clear();
    stopped.pause(Pause::Stopped, previous.result.clone());
    stopped.report_pending = false;
    stopped.moving = Some(Moving {
        key: key.to_owned(),
        on: on.to_owned(),
        destination,
        previous: Box::new(previous),
        pause_order: stopped.ordered_at(),
    });
    // 暂停与恢复所需的原状态存在同一个文件，一次替换并落盘。
    stopped.save(root)?;
    *card = stopped;
    Ok(())
}

fn pin_ref(card: &Card, moving: &Moving) -> String {
    format!(
        "refs/aigit/draft-pins/{}/{}",
        card.id,
        moving.previous.generation + 1
    )
}

/// 所有受理过的交接每轮都推进，即使本轮没收到发起者的快照。
pub fn advance(
    git: &Git,
    work: &Path,
    root: &Path,
    cards: &mut Cards,
    me: &str,
    history: &History,
) -> Result<bool> {
    let mut changed = false;
    for index in 0..cards.items.len() {
        let card = &cards.items[index];
        let Some(moving) = card.moving.clone().filter(|_| card.machine.is_none()) else {
            continue;
        };
        let generation = moving.previous.generation + 1;
        let receipt = cards.items.iter().find_map(|target| {
            (target.machine.as_deref() == Some(&moving.on) && target.id == card.id)
                .then(|| target.handoff_receipt(generation).cloned())
                .flatten()
        });
        let card = &mut cards.items[index];
        if !card.relay_results.contains_key(&moving.key) {
            let changed_card =
                if card.plan.on.as_deref() == Some(&moving.on) && card.generation == generation {
                    settle_offer(card, &moving, receipt)
                } else {
                    advance_stop(git, work, me, card, history, &moving)?
                };
            if !changed_card {
                continue;
            }
            card.save(root)?;
            changed = true;
        }
        if card.relay_results.contains_key(&moving.key) {
            git.delete_ref(&pin_ref(card, &moving))?;
            card.moving = None;
            card.save(root)?;
            changed = true;
        }
    }
    Ok(changed)
}

fn advance_stop(
    git: &Git,
    work: &Path,
    me: &str,
    card: &mut Card,
    history: &History,
    moving: &Moving,
) -> Result<bool> {
    if !card.here()
        || !card.paused()
        || card.generation != moving.previous.generation
        || card.ordered_at() != moving.pause_order
    {
        card.relay_results.insert(moving.key.clone(), cancelled());
        return Ok(true);
    }
    let mut offer = card.clone();
    offer.order.clone_from(&moving.previous.order);
    offer.result.clone_from(&moving.previous.result);
    let mut prepare = || -> Result<()> {
        handoff::require_drafts(work, me, &moving.on)?;
        handoff::pass(git, history, &mut offer, moving.on.clone())
    };
    // 旧进程退出后才记完整版本。锁仍占用时保留原进度。
    if handoff::running(git, card)? {
        return Ok(false);
    }
    match prepare() {
        Ok(()) => {
            if let Some(version) = offer.handoff.as_ref().and_then(|h| h.version.as_deref()) {
                git.update_ref(&pin_ref(card, moving), version)?;
            }
            // 指令号要晚于用于停旧进程的指令。
            let order = offer.order.as_mut().unwrap();
            order.at = order.at.max(moving.pause_order + 1);
            if let Some(destination) = &moving.destination {
                destination.apply(&mut offer.plan);
            }
            *card = offer;
        }
        Err(error) if error.is_code("running") => return Ok(false),
        Err(error) => {
            restore(card, moving, false);
            card.relay_results
                .insert(moving.key.clone(), failure(&error));
        }
    }
    Ok(true)
}

fn settle_offer(card: &mut Card, moving: &Moving, receipt: Option<Receipt>) -> bool {
    let Some(receipt) = receipt else {
        return false;
    };
    let response = match receipt {
        Receipt::Accepted => {
            card.handoff_orders = Some(moving.orders(card));
            card.handoff = None;
            json!({"ok":true,"generation":card.generation,"state":"active"})
        }
        Receipt::Cancelled { blocked } => {
            restore(card, moving, true);
            stop(card, blocked);
            cancelled()
        }
        Receipt::Dropped { result } => {
            restore(card, moving, true);
            card.finish(Close::Dropped, result, vec![], vec![]);
            cancelled()
        }
        Receipt::Failed { error, message } => {
            restore(card, moving, true);
            json!({"ok":false,"error":error,"message":message})
        }
    };
    card.relay_results.insert(moving.key.clone(), response);
    true
}

fn restore(card: &mut Card, moving: &Moving, after_offer: bool) {
    let mut previous = (*moving.previous).clone();
    previous.moving = card.moving.take();
    previous.execution = None;
    previous.relay_results = std::mem::take(&mut card.relay_results);
    previous.handoff_receipts = std::mem::take(&mut card.handoff_receipts);
    if after_offer {
        // 让已经见到目标轮次的机器认出恢复的原机，旧受理不能抢回执行权。
        previous.generation = card.generation + 1;
    }
    let previous_order = std::mem::replace(&mut previous.order, card.order.clone());
    previous.restore_after_move(
        previous.state,
        previous_order,
        previous.wait.clone(),
        previous.result.clone(),
        previous.report_pending,
    );
    *card = previous;
}

fn failure(error: &Error) -> Value {
    json!({"ok":false,"error":error.code,"message":error.message})
}

fn cancelled() -> Value {
    json!({"ok":false,"error":"cancelled","message":"换机交接已取消"})
}
