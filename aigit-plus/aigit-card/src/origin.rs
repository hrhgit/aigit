//! 按落地提交说明它在做哪张卡（`aigit-agent.origin.card = v1`）。

use crate::{card::Cards, facts, history::History};
use aigit_plugin_kit::{Result, err, git::Git};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::Path;

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    commits: Vec<String>,
}

pub fn run(git: &Git, root: &Path, work: &Path) -> Result<()> {
    let request: Request = serde_json::from_reader(std::io::stdin().lock())?;
    if request.protocol != 1 {
        return err("protocol", "不支持的提交来源协议");
    }
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    History::read(work).collect_landings(git, work, &mut cards)?;
    let commits: Map<String, Value> = request
        .commits
        .into_iter()
        .filter_map(|commit| {
            // 自动卡的目标只是当时的原话，说不清这件事，留给提交标题。
            let card = cards
                .items
                .iter()
                .find(|c| !c.auto && c.landed.contains(&commit))?;
            let goal = card.plan.headline()?;
            let alters = card.plan.alters.iter();
            let answer = json!({
                "name": format!("任务卡 {}", card.id),
                "text": format!("{goal}（详情 aigit card show {}）", card.id),
                "points": alters.map(|a| format!("会改变约定：{a}")).collect::<Vec<_>>(),
            });
            Some((commit, answer))
        })
        .collect();
    println!("{}", json!({"ok":true,"protocol":1,"commits":commits}));
    Ok(())
}
