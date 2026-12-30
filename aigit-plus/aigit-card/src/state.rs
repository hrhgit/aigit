//! 状态和原因只有这一份。等待条件每次用现有的卡重新核对。
use crate::card::{Card, Cards, Order};
use crate::history::{History, LandingState, TrunkState};
use crate::wait::Wait;
use aigit_plugin_kit::{Result, aigit, fsutil, git::Git, now};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prerequisite {
    Ready,
    Waiting,
    Dropped,
    Replaced,
    Reverted,
    Parked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "lowercase")]
pub enum State {
    Waiting,
    Active,
    Paused(Pause),
    Closed(Close),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pause {
    Stopped,
    Blocked,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Close {
    Done,
    Dropped,
    Replaced,
}

impl Card {
    pub(crate) fn awaiting_landing(&self) -> bool {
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
    pub fn wait_pending(&self, at: i64) -> bool {
        self.wait.as_ref().is_some_and(|w| w.is_pending(at))
    }
    pub fn waiting_until(&self) -> bool {
        self.waiting() && self.wait.is_some()
    }
    pub fn can_resume(&self) -> bool {
        !crate::handoff::progress::rejected(self) && (self.paused() || self.waiting_until())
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

    /// 列表里标出还有几项没做完或没验证。
    pub fn left_tag(&self) -> String {
        match self.left.len() {
            0 => String::new(),
            n => format!(" · 还剩 {n} 项没做完或没验证"),
        }
    }

    pub fn public(&self) -> Value {
        let mut value = json!(self);
        let fields = value.as_object_mut().unwrap();
        fields.remove("moving");
        fields.remove("handoff_orders");
        fields.remove("move_results");
        fields.remove("edit_pending");
        if !self.paused() && !self.closed() {
            value["reason"] = Value::Null;
        }
        // 对外保留原有字段，存卡和执行指令只认状态。
        if self.here() {
            value["dispatch_revision"] = json!(self.dispatch_revision());
        }
        if self.order.is_some() {
            value["order"]["stopped"] = json!(self.paused());
        }
        value
    }

    pub fn report_target(&self) -> Option<(&str, &str)> {
        let (_, session) = self.by.as_deref()?.split_once('/')?;
        Some((self.by_dir.as_deref()?, session))
    }

    pub fn mark_report(&mut self) {
        self.report_pending = (self.paused() || self.closed()) && self.report_target().is_some();
    }

    pub fn finish(
        &mut self,
        reason: Close,
        result: Option<String>,
        lessons: Vec<String>,
        left: Vec<String>,
    ) {
        self.edit_pending = false;
        self.end = Some(now());
        self.state = State::Closed(reason);
        self.wait = None;
        self.result = result;
        self.lessons = lessons;
        self.left = left;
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
        self.execution = None;
        self.state = State::Paused(reason);
        self.wait = None;
        self.result = result;
        self.order(None);
    }
    pub fn resume(&mut self, say: Option<String>) {
        self.launch = None;
        self.execution = None;
        self.state = State::Waiting;
        self.wait = None;
        self.result = None;
        self.left.clear();
        self.order(say);
    }
    /// 交接失败后恢复原任务状态，保持指令时间单调递增并保留补充说明。
    pub fn restore_after_move(
        &mut self,
        state: State,
        order: Option<Order>,
        wait: Option<Wait>,
        result: Option<String>,
        report_pending: bool,
    ) {
        self.state = state;
        self.wait = wait.map(|mut wait| {
            // 旧卡可能还未记开始等待时的指令，用交接前那条指令补上。
            wait.started_order_at
                .get_or_insert_with(|| order.as_ref().map_or(0, |order| order.at));
            wait
        });
        self.result = result;
        self.order = Some(Order {
            at: now().max(self.ordered_at() + 1),
            say: order.and_then(|o| o.say),
        });
        self.report_pending = report_pending;
    }
}

impl Cards {
    // 自己做的卡没有派工进程收场。只有确实在等落地或等前置卡可结算时才拿写锁核对。
    pub fn checked(root: &Path, work: &Path) -> Result<Self> {
        Self::checked_with(root, work, None)
    }

    pub fn checked_with(root: &Path, work: &Path, history: Option<&History>) -> Result<Self> {
        let mut cards = Self::load(root)?;
        let awaiting = cards.items.iter().any(Card::awaiting_landing);
        let settle_needed = if awaiting {
            true
        } else if cards.items.iter().any(|c| {
            c.machine.is_none() && c.plan.on.is_none() && c.waiting() && !c.plan.after.is_empty()
        }) {
            let mut probe = Self::default();
            probe.items.clone_from(&cards.items);
            probe.root.clone_from(&cards.root);
            crate::facts::load(root, &mut probe)?;
            probe.needs_settle(root, work, history)?
        } else {
            false
        };
        if settle_needed {
            let loaded;
            let history = if let Some(history) = history {
                history
            } else {
                let git = Self::git_from_root(root)
                    .map(Ok)
                    .unwrap_or_else(|| Git::discover(work, false))?;
                loaded = History::read(&git, work);
                &loaded
            };
            let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            history.invalidate_changes();
            let mut working = Self::load(root)?;
            crate::facts::load(root, &mut working)?;
            working.finish_manual(root, work, history)?;
            working.settle(root, Some(history))?;
            cards = Self::load(root)?;
        }
        Ok(cards)
    }

    pub fn finish_manual(&mut self, root: &Path, work: &Path, history: &History) -> Result<()> {
        if !self.items.iter().any(Card::awaiting_landing) {
            return Ok(());
        }
        // 先核对实际目录，再读版本。这样在两步之间新记下的版本也会被看见。
        let mut by_dir = std::collections::HashMap::new();
        for card in self.items.iter_mut().filter(|c| c.awaiting_landing()) {
            let dir = Path::new(&card.dir);
            let Some(clean) =
                *by_dir
                    .entry(dir.to_path_buf())
                    .or_insert_with(|| match dir.try_exists() {
                        Ok(false) => None,
                        Ok(true) => Some(
                            aigit::json(dir, &["status", "--record-only", "--json"])
                                .is_some_and(|(ok, row)| ok && row["record"]["state"] == "clean"),
                        ),
                        Err(_) => Some(false),
                    })
            else {
                continue;
            };
            if card.manual_record_clean != Some(clean) {
                card.manual_record_clean = Some(clean);
                card.save(root)?;
            }
        }
        let git = Self::git_from_root(root)
            .map(Ok)
            .unwrap_or_else(|| Git::discover(work, false))?;
        history.invalidate_changes();
        self.trunk = None;
        history.collect_landings(&git, work, self)?;
        let mut finished = false;
        for card in self.items.iter_mut().filter(|c| c.awaiting_landing()) {
            let Some(delivery) = &card.local_delivery else {
                continue;
            };
            let recorded = card.manual_record_clean.unwrap_or(!delivery.is_empty());
            if !recorded || !card.pending.is_empty() {
                continue;
            }
            let result = card.result.take();
            let lessons = std::mem::take(&mut card.lessons);
            let left = std::mem::take(&mut card.left);
            card.finish(Close::Done, result, lessons, left);
            card.manual_record_clean = None;
            card.save(root)?;
            finished = true;
        }
        if finished {
            self.collected = false;
        }
        Ok(())
    }

    fn prerequisite(&self, id: &str) -> Option<&Card> {
        self.items.iter().find(|c| c.id == id && self.visible(c))
    }

    pub fn prepare_prerequisites(
        &mut self,
        git: &Git,
        work: &Path,
        history: Option<&History>,
    ) -> Result<()> {
        let done_prereqs: Vec<bool> = self
            .items
            .iter()
            .filter(|c| c.waiting() && !c.plan.after.is_empty())
            .flat_map(|c| c.plan.after.iter())
            .filter_map(|id| self.prerequisite(id))
            .filter(|p| p.done())
            .map(|p| {
                let w = self.worker(p);
                w.machine.is_none() && w.plan.on.is_none()
            })
            .collect();
        if done_prereqs.is_empty() {
            return Ok(());
        }
        if !self.collected && done_prereqs.iter().any(|&local| local) {
            match history {
                Some(h) => h.collect_landings(git, work, self)?,
                None => History::read(git, work).collect_landings(git, work, self)?,
            }
        }
        if self.trunk.is_none() {
            self.trunk = Some(TrunkState::read(git)?);
        }
        Ok(())
    }

    fn prerequisite_status(
        &self,
        id: &str,
        git: Option<&Git>,
        trunk: Option<&TrunkState>,
    ) -> Prerequisite {
        let Some(prev) = self.prerequisite(id) else {
            return Prerequisite::Waiting;
        };
        match prev.state {
            State::Closed(Close::Dropped) => return Prerequisite::Dropped,
            State::Closed(Close::Replaced) => return Prerequisite::Replaced,
            State::Closed(Close::Done) => {}
            _ => return Prerequisite::Waiting,
        }
        let Some(delivery) = prev.delivery_for(self.worker(prev)) else {
            return Prerequisite::Waiting;
        };
        if delivery.is_empty() {
            return Prerequisite::Ready;
        }
        let (Some(git), Some(trunk)) = (git, trunk) else {
            return Prerequisite::Waiting;
        };
        match delivery.status(git, trunk) {
            Ok(LandingState::Live) => Prerequisite::Ready,
            Ok(LandingState::Parked) => Prerequisite::Parked,
            Ok(LandingState::Reverted) => Prerequisite::Reverted,
            Ok(LandingState::Missing) | Err(_) => Prerequisite::Waiting,
        }
    }

    fn evaluate_prerequisite(&self, id: &str) -> Prerequisite {
        let Some(prev) = self.prerequisite(id) else {
            return Prerequisite::Waiting;
        };
        if !prev.done() {
            return self.prerequisite_status(id, None, None);
        }
        let worker = self.worker(prev);
        let needs_local = worker.machine.is_none() && worker.plan.on.is_none();
        if self.trunk.is_some() && (self.collected || !needs_local) {
            let git = self.git();
            return self.prerequisite_status(id, git.as_ref(), self.trunk.as_ref());
        }
        let Some(root) = self.root.as_deref() else {
            return self.prerequisite_status(id, None, self.trunk.as_ref());
        };
        let Some(git) = Self::git_from_root(root) else {
            return Prerequisite::Waiting;
        };
        if !self.collected && needs_local {
            let Ok(mut fresh) = Self::load(root) else {
                return Prerequisite::Waiting;
            };
            if crate::facts::load(root, &mut fresh).is_err()
                || fresh
                    .prepare_prerequisites(&git, &git.common_dir, None)
                    .is_err()
            {
                return Prerequisite::Waiting;
            }
            return fresh.prerequisite_status(id, Some(&git), fresh.trunk.as_ref());
        }
        let Ok(trunk) = TrunkState::read(&git) else {
            return Prerequisite::Waiting;
        };
        self.prerequisite_status(id, Some(&git), Some(&trunk))
    }

    pub fn ready(&self, card: &Card) -> bool {
        card.waiting()
            && !crate::handoff::progress::rejected(card)
            && !card.wait_pending(now())
            && card
                .plan
                .after
                .iter()
                .all(|id| self.evaluate_prerequisite(id) == Prerequisite::Ready)
    }

    pub fn observe(&self, card: &Card, row: &mut Value) {
        if card.waiting() {
            let after: Vec<_> = card
                .plan
                .after
                .iter()
                .filter(|id| self.evaluate_prerequisite(id) != Prerequisite::Ready)
                .collect();
            row["waiting_for"] = json!(after);
        }
        self.observe_worker(card, row);
        crate::relay::observe(self, card, row);
    }

    fn needs_settle(
        &mut self,
        root: &Path,
        work: &Path,
        history: Option<&History>,
    ) -> Result<bool> {
        let git = Self::git_from_root(root);
        if let Some(git) = &git {
            self.prepare_prerequisites(git, work, history)?;
        }
        for card in &self.items {
            if card.machine.is_some() || card.plan.on.is_some() || !card.waiting() {
                continue;
            }
            let blocked = card.plan.after.iter().any(|id| {
                block_reason(
                    id,
                    self.prerequisite_status(id, git.as_ref(), self.trunk.as_ref()),
                )
                .is_some()
            });
            if blocked {
                return Ok(true);
            }
            if card.plan.to.is_none()
                && !card.wait_pending(now())
                && card.plan.after.iter().all(|id| {
                    self.prerequisite_status(id, git.as_ref(), self.trunk.as_ref())
                        == Prerequisite::Ready
                })
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 在写卡和收卡的写锁内更新。派出去的卡由 start 认领，自己做的卡直接恢复。
    pub fn settle(&mut self, root: &Path, history: Option<&History>) -> Result<bool> {
        if !self
            .items
            .iter()
            .any(|c| c.machine.is_none() && c.plan.on.is_none() && c.waiting())
        {
            return Ok(false);
        }
        let git = Self::git_from_root(root);
        if let Some(git) = git.as_ref() {
            self.prepare_prerequisites(git, &git.common_dir, history)?;
        }
        let mut changed = false;
        for i in 0..self.items.len() {
            let card = &self.items[i];
            if card.machine.is_some() || card.plan.on.is_some() || !card.waiting() {
                continue;
            }
            let blocked = card.plan.after.iter().find_map(|id| {
                let status = self.prerequisite_status(id, git.as_ref(), self.trunk.as_ref());
                block_reason(id, status)
            });
            if let Some(why) = blocked {
                self.items[i].pause(Pause::Blocked, Some(why));
            } else if card.plan.to.is_none()
                && !card.wait_pending(now())
                && card.plan.after.iter().all(|id| {
                    self.prerequisite_status(id, git.as_ref(), self.trunk.as_ref())
                        == Prerequisite::Ready
                })
            {
                self.items[i].state = State::Active;
                self.items[i].wait = None;
            } else {
                continue;
            }
            self.items[i].save(root)?;
            changed = true;
        }
        Ok(changed)
    }
}

fn block_reason(id: &str, status: Prerequisite) -> Option<String> {
    match status {
        Prerequisite::Dropped => Some(format!(
            "前置任务卡 {id} 已经放弃，请改用其他前置卡或放弃本卡"
        )),
        Prerequisite::Replaced => Some(format!(
            "前置任务卡 {id} 已经被替换，请改用其他前置卡或放弃本卡"
        )),
        Prerequisite::Reverted => Some(format!(
            "前置任务卡 {id} 的落地已被撤回，请重新落地、改用其他前置卡或放弃本卡"
        )),
        Prerequisite::Parked => Some(format!(
            "前置任务卡 {id} 的落地已被停放，请等放回后继续、改用其他前置卡或放弃本卡"
        )),
        Prerequisite::Ready | Prerequisite::Waiting => None,
    }
}
