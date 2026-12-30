use crate::{
    card::Cards,
    facts,
    history::{
        History,
        changes::{self, Probe},
        turns::Answer,
    },
    wait,
};
use aigit_plugin_kit::{Global, Result, git::Git, hash::sha256_hex, now, platform};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs, path::Path};

// A conditional list needs no card bodies or saved replies when its inputs
// match. Pending manual cards and waiting prerequisites must still be checked.
#[derive(Serialize, Deserialize)]
struct Previous {
    revision: String,
    files: String,
    event: i64,
    relevant: i64,
    changes: String,
    turns: String,
    sources: BTreeMap<String, String>,
}

impl Previous {
    // None means the caller can use its previous answer. If the provider fails,
    // keep that result for this invocation instead of asking a second time.
    fn refresh(mut self, git: &Git, dir: &Path, name: &str) -> Result<Option<History>> {
        let Some(answer) = Answer::fetch(dir, &self.sources) else {
            return Ok(Some(History::unavailable()));
        };
        let mut probe = None;
        if answer.unchanged(&self.turns) {
            let check = Probe::read(dir, self.relevant, self.event)?;
            if let Some(end) = check.unchanged_through(&self.changes)? {
                if end != self.event {
                    self.event = end;
                    changes::save(git, name, &self);
                }
                return Ok(None);
            }
            probe = Some(check);
        }
        let history = History::from_sessions(git, dir, Some(answer));
        history.probe.replace(probe);
        Ok(Some(history))
    }
}

fn file_revision(root: &Path) -> Option<String> {
    let mut inputs = BTreeMap::new();
    for dir in [root.to_owned(), root.join("received")] {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let path = entry.ok()?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                || path
                    .file_name()
                    .is_some_and(|name| name == "relay" || name == "present")
            {
                inputs.insert(path.clone(), platform::file_stamp(&path)?);
            }
        }
    }
    Some(sha256_hex(&serde_json::to_vec(&inputs).ok()?))
}

pub fn run(
    global: &Global,
    git: &Git,
    dir: &Path,
    root: &Path,
    all: bool,
    summary: bool,
    if_revision: Option<&str>,
) -> Result<()> {
    let name = if summary {
        "list-summary-v3"
    } else {
        "list-v3"
    };
    let files = all.then(|| file_revision(root)).flatten();
    let history = if let (Some(token), Some(stamp)) = (if_revision, &files)
        && let Some(previous) = changes::cached::<Previous>(git, name)
        && token == previous.revision
        && stamp == &previous.files
    {
        let Some(history) = previous.refresh(git, dir, name)? else {
            global.say(
                json!({"ok":true,"errors":[],"turns_available":true,
                "revision":token,"unchanged":true}),
                "任务卡没有变化",
            );
            return Ok(());
        };
        history
    } else {
        History::read(git, dir)
    };
    let mut cards = Cards::checked_with(root, dir, Some(&history))?;
    facts::load(root, &mut cards)?;
    let mut answer = json!({"ok":true, "errors":cards.errors, "turns_available":history.available});
    if all {
        let (event, relevant, changes) = history.changes_revision(git, dir)?;
        let current = revision(&cards, &history, summary, relevant, &changes)?;
        let unchanged = if_revision == Some(current.as_str());
        answer["revision"] = json!(current);
        answer["unchanged"] = json!(unchanged);
        if let Some(files) = files
            && history.available
            && cards.errors.is_empty()
            && !cards.items.iter().any(|c| {
                c.awaiting_landing()
                    || (c.machine.is_none() && c.waiting() && !c.plan.after.is_empty())
            })
        {
            let previous = Previous {
                revision: current,
                files,
                event,
                relevant,
                changes,
                turns: history.revision.clone(),
                sources: history.sources.clone(),
            };
            changes::save(git, name, &previous);
        }
        if unchanged {
            global.say(answer, "任务卡没有变化");
            return Ok(());
        }
    }
    history.collect(git, dir, &mut cards)?;
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    let at = now();
    for card in cards
        .items
        .iter()
        .filter(|c| (all || !c.closed()) && cards.visible(c))
    {
        lines.push(format!(
            "{} {} {} {}{}{}{}{}",
            card.id,
            card.label(),
            card.agent
                .as_deref()
                .or(card.plan.to.as_deref())
                .unwrap_or("会话未知"),
            if card.auto { "自动 " } else { "" },
            card.plan.headline().unwrap_or("原话未知"),
            wait::line_tag(wait::effective(&cards, card), at),
            card.left_tag(),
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
    cards: &Cards,
    history: &History,
    summary: bool,
    relevant: i64,
    changes: &str,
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
        3,
        summary,
        relevant,
        changes,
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
