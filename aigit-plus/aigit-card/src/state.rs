//! 状态和原因只有这一份。等待条件每次用现有的卡重新核对。
use crate::card::{Card, Cards, Order};
use aigit_plugin_kit::{Result, center, fsutil, git, now};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "lowercase")]
pub enum State {
    Waiting,
    Active,
    Paused(Pause),
    Closed(Close),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pause {
    Stopped,
    Blocked,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Close {
    Done,
    Dropped,
    Replaced,
}

impl Card {
    fn awaiting_landing(&self) -> bool {
        self.machine.is_none() && self.plan.to.is_none() && self.active() && self.result.is_some()
    }
    pub fn active(&self) -> bool {
        self.state == State::Active
    }
    pub fn waiting(&self) -> bool {
        self.state == State::Waiting
    }
    pub fn paused(&self) -> bool {
        matches!(self.state, State::Paused(_))
    }
    pub fn closed(&self) -> bool {
        matches!(self.state, State::Closed(_))
    }
    pub fn done(&self) -> bool {
        self.state == State::Closed(Close::Done)
    }
    pub fn ordered_at(&self) -> i64 {
        self.order.as_ref().map_or(0, |o| o.at)
    }

    pub fn label(&self) -> &'static str {
        match self.state {
            State::Active => "active",
            State::Waiting => "waiting",
            State::Paused(Pause::Stopped) => "paused (stopped)",
            State::Paused(Pause::Blocked) => "paused (blocked)",
            State::Paused(Pause::Failed) => "paused (failed)",
            State::Closed(Close::Done) => "closed (done)",
            State::Closed(Close::Dropped) => "closed (dropped)",
            State::Closed(Close::Replaced) => "closed (replaced)",
        }
    }

    pub fn public(&self) -> Value {
        let mut value = json!(self);
        if !self.paused() && !self.closed() {
            value["reason"] = Value::Null;
        }
        // 对外保留原有字段，存卡和执行指令只认状态。
        if self.order.is_some() {
            value["order"]["stopped"] = json!(self.paused());
        }
        value
    }

    pub fn mark_report(&mut self) {
        self.report_pending = (self.paused() || self.closed())
            && self.by_dir.is_some()
            && self.by.as_deref().is_some_and(|by| by.contains('/'));
    }

    pub fn finish(&mut self, reason: Close, result: Option<String>, lessons: Vec<String>) {
        self.end = Some(now());
        self.state = State::Closed(reason);
        self.result = result;
        self.lessons = lessons;
        self.mark_report();
    }

    // 即使双方的钟有偏差，也比已经见过的指令晚。
    fn order(&mut self, say: Option<String>) {
        self.order = Some(Order {
            at: now().max(self.ordered_at() + 1),
            say,
        });
        self.mark_report();
    }
    pub fn pause(&mut self, reason: Pause, result: Option<String>) {
        self.state = State::Paused(reason);
        self.result = result;
        self.order(None);
    }
    pub fn resume(&mut self, say: Option<String>) {
        self.state = State::Waiting;
        self.result = None;
        self.order(say);
    }
}

impl Cards {
    // 自己做的卡没有派工进程收场。只有确实在等落地时才重读、在写锁内核对。
    pub fn checked(root: &Path, work: &Path) -> Result<Self> {
        let mut cards = Self::load(root)?;
        if cards.items.iter().any(Card::awaiting_landing) {
            let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            cards = Self::load(root)?;
            cards.finish_manual(root, work)?;
            cards.settle(root)?;
        }
        Ok(cards)
    }

    pub fn finish_manual(&mut self, root: &Path, work: &Path) -> Result<()> {
        if !self.items.iter().any(Card::awaiting_landing) {
            return Ok(());
        }
        let open = center::changes_open(work, false)?;
        for card in self.items.iter_mut().filter(|c| c.awaiting_landing()) {
            let pending = open["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|change| change["dir"]["path"] == card.dir && change["latest_landed"] != true);
            if pending {
                continue;
            }
            let status = git::output(
                git::command(Path::new(&card.dir)).args(["status", "--porcelain"]),
                None,
            );
            match status
                .and_then(|out| out.checked(|| format!("核对任务卡 {} 的工作目录", card.id)))
            {
                Ok(out) if out.stdout.is_empty() => {
                    let result = card.result.take();
                    let lessons = std::mem::take(&mut card.lessons);
                    card.finish(Close::Done, result, lessons);
                    card.save(root)?;
                }
                Ok(_) => (),
                Err(error) => self.errors.push(format!("{}：{error}", card.dir)),
            }
        }
        Ok(())
    }

    fn prerequisite(&self, id: &str) -> Option<&Card> {
        self.items.iter().find(|c| c.id == id)
    }

    pub fn ready(&self, card: &Card) -> bool {
        card.waiting()
            && card
                .plan
                .after
                .iter()
                .all(|id| self.prerequisite(id).is_some_and(Card::done))
    }

    pub fn observe(&self, card: &Card, row: &mut Value) {
        if card.waiting() {
            let after: Vec<_> = card
                .plan
                .after
                .iter()
                .filter(|id| !self.prerequisite(id).is_some_and(Card::done))
                .collect();
            row["waiting_for"] = json!(after);
        }
        if let Some(machine) = &card.plan.on {
            row["confirmed"] = json!(self.items.iter().any(|other| {
                other.machine.as_ref() == Some(machine)
                    && other.plan.follows.as_ref() == Some(&card.id)
                    && other.ordered_at() >= card.ordered_at()
                    && (!card.closed() || other.state == card.state)
            }));
        }
    }

    /// 在写卡和收卡的写锁内更新。派出去的卡由 start 认领，自己做的卡直接恢复。
    pub fn settle(&mut self, root: &Path) -> Result<()> {
        for i in 0..self.items.len() {
            let card = &self.items[i];
            if card.machine.is_some() || !card.waiting() {
                continue;
            }
            let impossible = card
                .plan
                .after
                .iter()
                .filter_map(|id| self.prerequisite(id))
                .find(|c| c.closed() && !c.done());
            if let Some(prev) = impossible {
                let why = format!(
                    "前置任务卡 {} 已经{}，请改用其他前置卡或放弃本卡",
                    prev.id,
                    if prev.state == State::Closed(Close::Dropped) {
                        "放弃"
                    } else {
                        "被替换"
                    }
                );
                self.items[i].pause(Pause::Blocked, Some(why));
            } else if card.plan.to.is_none() && self.ready(card) {
                self.items[i].state = State::Active;
            } else {
                continue;
            }
            self.items[i].save(root)?;
        }
        Ok(())
    }
}
