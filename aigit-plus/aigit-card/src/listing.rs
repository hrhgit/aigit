use crate::{card::Cards, history::History, wait};
use aigit_plugin_kit::{Global, Result, center, git::Git, hash::sha256_hex, now};
use serde_json::json;
use std::path::Path;

pub fn run(
    global: &Global,
    git: &Git,
    dir: &Path,
    cards: &mut Cards,
    history: &History,
    all: bool,
    if_revision: Option<&str>,
) -> Result<()> {
    let mut answer = json!({
        "ok":true, "errors":cards.errors, "turns_available":history.available
    });
    if all {
        let current = revision(dir, cards, history)?;
        let unchanged = if_revision == Some(current.as_str());
        answer["revision"] = json!(current);
        answer["unchanged"] = json!(unchanged);
        if unchanged {
            global.say(answer, "任务卡没有变化");
            return Ok(());
        }
    }
    history.collect(git, dir, cards)?;
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    let at = now();
    for card in cards
        .items
        .iter()
        .filter(|c| (all || !c.closed()) && cards.visible(c))
    {
        lines.push(format!(
            "{} {} {} {}{}{}{}",
            card.id,
            card.label(),
            card.agent
                .as_deref()
                .or(card.plan.to.as_deref())
                .unwrap_or("会话未知"),
            if card.auto { "自动 " } else { "" },
            card.plan.headline().unwrap_or("原话未知"),
            wait::line_tag(wait::effective(cards, card), at),
            card.location()
        ));
        let mut row = history.detail(card);
        cards.observe(card, &mut row);
        rows.push(row);
    }
    answer["cards"] = json!(rows);
    global.say(answer, lines.join("\n"));
    Ok(())
}

fn revision(dir: &Path, cards: &Cards, history: &History) -> Result<String> {
    // Observe the event position before collecting changes. Events that arrive
    // during collection invalidate this revision on the next query.
    let head = center::request(dir, &json!({"op":"main"}))?;
    let stored = History::default();
    let rows: Vec<_> = cards.items.iter().map(|card| stored.detail(card)).collect();
    let inputs = json!({
        "version":1, "machine":head["machine"], "main":head["main"],
        "event":head["last_event"], "cards":rows, "turns":history.turns,
        "turns_available":history.available, "errors":cards.errors,
    });
    Ok(sha256_hex(&serde_json::to_vec(&inputs)?))
}
