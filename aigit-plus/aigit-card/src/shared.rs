//! 一张卡的发起记录和接单记录分别由本机维护。显示时合在一起，写入只发给当前执行者。
use crate::card::{Card, Cards};
use serde_json::{Value, json};

impl Card {
    pub fn accepted(&self, order: &Card) -> bool {
        self.machine == order.plan.on
            && order.plan.on.is_some()
            && (self.id == order.id
                && self.generation >= order.generation
                && self.assigned_by.is_some()
                || self.plan.follows.as_ref() == Some(&order.id) && self.assigned_by.is_none())
    }
}

impl Cards {
    /// 只折叠有明确派工关系的同号卡。没有关系的同号卡仍报歧义。
    pub fn visible(&self, card: &Card) -> bool {
        if card.machine.is_none() || card.plan.to.is_none() {
            return true;
        }
        !self.items.iter().any(|other| {
            if other.id != card.id || other.plan.to.is_none() || other.machine == card.machine {
                return false;
            }
            if card.assigned_by.is_none()
                && other.assigned_by.is_none()
                && card.generation == 0
                && other.generation == 0
            {
                return false;
            }
            other.machine.is_none()
                || (other.generation, other.plan.on.is_none(), &other.machine)
                    > (card.generation, card.plan.on.is_none(), &card.machine)
        })
    }
    pub fn worker<'a>(&'a self, card: &'a Card) -> &'a Card {
        self.items
            .iter()
            .filter(|c| c.accepted(card) || (c.id == card.id && c.generation > card.generation))
            .max_by_key(|c| (c.generation, c.plan.on.is_none(), c.ordered_at()))
            .unwrap_or(card)
    }
    pub fn observe_worker(&self, card: &Card, row: &mut Value) {
        if card.plan.to.is_none() {
            return;
        }
        let worker = self.worker(card);
        let machine = worker.plan.on.as_ref().or(worker.machine.as_ref());
        row["worker_machine"] = json!(machine);
        row["execution_machine"] = json!(machine.or_else(|| {
            self.local_machine
                .get_or_init(|| {
                    let git = self.git()?;
                    let info =
                        aigit_plugin_kit::center::request(&git.common_dir, &json!({"op":"main"}))
                            .ok()?;
                    info["machine"].as_str().map(str::to_owned)
                })
                .as_ref()
        }));
        row["worker_id"] = json!(worker.id);
        row["launch"] = worker.launch_view();
        row["model"] = json!(worker.plan.model);
        row["effort"] = json!(worker.plan.effort);
        row["speed"] = json!(worker.plan.speed);
        row["running"] = json!(worker.running);
        row["worker_available"] = json!(!worker.unavailable);
        if card.plan.on.is_some() {
            row["confirmed"] = json!(
                !crate::relay::has_pending_operation(self, &card.id)
                    && !worker.unavailable
                    && worker.plan.on.is_none()
                    && !crate::handoff::progress::awaiting_claim(worker)
                    && (worker.generation, worker.ordered_at())
                        >= (card.generation, card.ordered_at())
                    && (!card.closed() || worker.state == card.state)
            );
            row["on"] = json!(machine);
        }
        if !std::ptr::eq(card, worker) {
            row["actual"] = json!(worker.actual);
            row["actual_total"] = json!(worker.actual_total);
            row["pending"] = json!(worker.pending);
            row["landed"] = json!(worker.landed);
            row["live_landings"] = json!(worker.live_landings);
            row["dir"] = json!(worker.dir);
            row["log"] = json!(worker.log);
            row["agent"] = json!(worker.agent);
            row["last"] = json!(worker.last);
            row["turns_available"] = json!(false);
            if (worker.generation, worker.ordered_at()) >= (card.generation, card.ordered_at()) {
                if let Some(wait) = &worker.wait {
                    row["wait"] = json!(wait);
                } else if let Some(fields) = row.as_object_mut() {
                    fields.remove("wait");
                }
            }
        }
    }
}
