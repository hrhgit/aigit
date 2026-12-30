//! 派工只需要判断能否开工、是否续做和本轮有没有结果。完整任务内容由认领时返回。
use crate::{
    card::{Card, Cards},
    facts,
};
use aigit_plugin_kit::{Global, Result, center, err, fsutil, git::Git};
use serde_json::{Map, Value, json};
use std::path::Path;

fn claimed(cards: &Cards) -> impl Iterator<Item = &str> {
    cards
        .items
        .iter()
        .filter(|card| card.here() && !card.closed() && !card.dir.is_empty())
        .map(|card| card.dir.as_str())
}

impl Cards {
    /// 通知派工和派工取卡时遵循相同的归属、依赖和等待条件。
    pub fn dispatch_wanted(&self, card: &Card) -> bool {
        card.here() && (card.active() || self.ready(card)) && std::ptr::eq(self.worker(card), card)
    }
}

/// 同批的另一张卡可能已经用过这个目录、暂停并释放目录锁。持卡写锁再核实，
/// 复用目录的同步和交接写入都须在核实之后。
pub fn prepare_dir(cards: &Cards, dir: &Path, sync: bool, occupied: &'static str) -> Result<()> {
    if claimed(cards).any(|used| fsutil::same_dir(Path::new(used), dir)) {
        return err(occupied, "目录已被另一张任务卡占用");
    }
    if sync {
        center::command_json(dir, &["sync", "--json"])?;
    }
    Ok(())
}

pub fn state(global: &Global, git: &Git, root: &Path, work: &Path, ids: &[String]) -> Result<()> {
    let mut cards = Cards::checked(root, work)?;
    facts::load(root, &mut cards)?;
    cards.prepare_prerequisites(git, work, None)?;
    let mut rows = Map::new();
    let mut needs_dir = false;
    for id in ids {
        let row = match cards.find(id) {
            Ok(index) => {
                let card = &cards.items[index];
                needs_dir |= card.here() && card.waiting() && card.dir.is_empty();
                dispatch_row(&cards, card)
            }
            Err(error) => error.to_json(),
        };
        rows.insert(id.clone(), row);
    }
    let dirs = if needs_dir {
        claimed(&cards).collect()
    } else {
        Vec::new()
    };
    global.say(json!({"ok":true,"cards":rows,"claimed":dirs}), "");
    Ok(())
}

fn dispatch_row(cards: &Cards, card: &Card) -> Value {
    let wanted = cards.dispatch_wanted(card);
    let mut row = json!({
        "ok":true, "id":card.id, "wanted":wanted, "dispatch_revision":card.dispatch_revision(),
        "agent":card.agent, "to":card.plan.to, "model":card.plan.model, "dir":card.dir,
        "start":card.start, "order":card.order, "wait":card.wait, "message":card.message,
        "execution":card.execution, "result":card.result, "resume_only":card.resume_only,
        "launch":card.launch_view(),
    });
    row["state"] = json!(card.state)["state"].take();
    if wanted && card.pending_append() {
        row["resume_only"] = json!(true);
        match crate::append::source(cards, card) {
            Ok(previous) => {
                row["dir"] = json!(previous.dir);
                row["agent"] = json!(previous.agent);
                row["append"] = json!(previous.id);
            }
            Err(error) => row["append_error"] = error.to_json(),
        }
    }
    row
}
