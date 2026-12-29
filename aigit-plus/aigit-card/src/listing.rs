use crate::{card::Cards, history::History, wait};
use aigit_plugin_kit::{Global, Result, git::Git, hash::sha256_hex, now};
use serde_json::json;
use std::path::Path;

pub fn run(
    global: &Global,
    git: &Git,
    dir: &Path,
    cards: &mut Cards,
    history: &History,
    all: bool,
    summary: bool,
    if_revision: Option<&str>,
) -> Result<()> {
    let mut answer = json!({
        "ok":true, "errors":cards.errors, "turns_available":history.available
    });
    if all {
        let current = revision(git, dir, cards, history, summary)?;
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
        let mut row = if summary {
            history.summary(card)
        } else {
            history.detail(card)
        };
        cards.observe(card, &mut row);
        rows.push(row);
    }
    answer["cards"] = serde_json::Value::Array(rows);
    global.say(answer, lines.join("\n"));
    Ok(())
}

fn revision(
    git: &Git,
    dir: &Path,
    cards: &Cards,
    history: &History,
    summary: bool,
) -> Result<String> {
    // Stored local cards are directly serializable. Remote cards also carry
    // derived fields from their originating machine and relay acknowledgements.
    let remote = cards
        .items
        .iter()
        .filter(|c| c.machine.is_some())
        .map(|card| {
            (
                &card.machine,
                card.unavailable,
                card.running,
                card.last,
                card.auto,
                &card.actual,
                card.actual_total,
                &card.landed,
                &card.live_landings,
                &card.pending,
                card.from_reply,
            )
        })
        .collect::<Vec<_>>();
    let inputs = (
        2,
        summary,
        history.changes_revision(git, dir)?,
        &history.revision,
        history.available,
        &cards.items,
        remote,
        &cards.mail,
        &cards.outgoing,
        &cards.errors,
    );
    Ok(sha256_hex(&serde_json::to_vec(&inputs)?))
}
