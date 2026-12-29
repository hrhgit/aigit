//! 按落地提交说明它在做哪张卡（`aigit-agent.origin.card = v1`）。

use crate::{card::Cards, facts, history::History};
use aigit_plugin_kit::{Result, err, git::Git};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, path::Path};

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
    if !request.commits.is_empty() && cards.items.iter().any(|c| !c.auto && c.machine.is_none()) {
        History::read(git, work).origins(git, work, &mut cards, &request.commits)?;
    }
    let mut by_commit = HashMap::new();
    // 自动卡的目标只是当时的原话，留给提交标题。与原查询一样优先取排在前面的卡。
    for card in cards.items.iter().filter(|c| !c.auto) {
        for commit in &card.landed {
            by_commit.entry(commit.as_str()).or_insert(card);
        }
    }
    let commits: Map<String, Value> = request
        .commits
        .into_iter()
        .filter_map(|commit| {
            let card = by_commit.get(commit.as_str())?;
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
