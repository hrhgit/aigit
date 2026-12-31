//! Request history as observed by the host hooks.

use super::{json_log, place::Place, store};
use crate::contract::{HookEvent, Moment, Reply, TurnOutcome};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod activity;
mod read;
pub(super) use read::{USAGE, command, text};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Row {
    Start {
        at: u64,
        agent: String,
        session: String,
        dir: String,
        text: Option<String>,
        text_cut: bool,
    },
    End {
        at: u64,
        outcome: TurnOutcome,
        background: Option<bool>,
        reply: Option<String>,
        reply_cut: bool,
    },
    Closed {
        at: u64,
    },
}

fn root(data: &Path) -> PathBuf {
    store::home(data).join("turns")
}

pub(super) fn has_record(data: &Path, agent: &str) -> bool {
    root(data)
        .join(store::key(agent))
        .metadata()
        .is_ok_and(|m| m.len() > 0)
}

fn original(text: Option<&str>) -> (Option<String>, bool) {
    let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
        return (None, false);
    };
    match text.char_indices().nth(4000) {
        Some((end, _)) => (Some(text[..end].to_owned()), true),
        None => (Some(text.to_owned()), false),
    }
}

pub(super) fn records(event: &HookEvent) -> bool {
    event.subagent.is_none()
        && event
            .session
            .as_ref()
            .is_some_and(|id| !id.trim().is_empty())
        && matches!(
            event.moment,
            Moment::TurnStart | Moment::BeforeModel | Moment::SessionEnd | Moment::TurnEnd
        )
}

pub(super) fn before_decision(place: &Place, event: &HookEvent, at: u64) {
    match event.moment {
        Moment::TurnStart | Moment::BeforeModel => {
            write(place, event, |path, session| {
                if event.moment == Moment::BeforeModel
                    && matches!(
                        json_log::last(path)?,
                        Some(Row::Start { .. } | Row::Closed { .. })
                    )
                {
                    return Ok(None);
                }
                let (text, text_cut) = original(
                    (event.moment == Moment::TurnStart)
                        .then_some(event.prompt.as_deref())
                        .flatten(),
                );
                Ok(Some(Row::Start {
                    at,
                    agent: event.host.clone(),
                    session: session.to_owned(),
                    dir: place.root.to_string_lossy().into_owned(),
                    text,
                    text_cut,
                }))
            });
        }
        Moment::SessionEnd => write(place, event, |_, _| Ok(Some(Row::Closed { at }))),
        _ => {}
    }
}

pub(super) fn after_decision(place: &Place, event: &HookEvent, at: u64, reply: Option<&Reply>) {
    if event.moment != Moment::TurnEnd || matches!(reply, Some(Reply::Continue { .. })) {
        return;
    }
    write(place, event, |path, _| {
        if !matches!(
            json_log::last(path)?,
            Some(Row::Start { .. } | Row::End { .. })
        ) {
            return Ok(None);
        }
        let stop = event.turn_end.as_ref();
        let (reply, reply_cut) = original(stop.and_then(|end| end.reply.as_deref()));
        Ok(Some(Row::End {
            at,
            outcome: stop.map_or(TurnOutcome::Unknown, |end| end.outcome),
            background: stop.and_then(|end| end.background),
            reply,
            reply_cut,
        }))
    });
}

fn write(
    place: &Place,
    event: &HookEvent,
    row: impl FnOnce(&Path, &str) -> std::io::Result<Option<Row>>,
) {
    let Some(session) = event.session.as_deref() else {
        return;
    };
    let root = root(&place.data());
    let path = root.join(store::key(&format!("{}/{session}", event.host)));
    let result = (|| {
        if let Some(row) = row(&path, session)? {
            let mut bytes = serde_json::to_vec(&row)?;
            bytes.push(b'\n');
            std::fs::create_dir_all(root)?;
            json_log::append(&path, &bytes)?;
        }
        Ok::<_, std::io::Error>(())
    })();
    if let Err(error) = result {
        aigit_plugin_kit::warn!("aigit-agent: 写入请求记录 {} 失败：{error}", path.display());
    }
}

/// Sessions with a turn running in this directory. This alone does not say
/// which of them issued the current command.
pub(super) fn running_agents(place: &Place) -> std::io::Result<std::collections::BTreeSet<String>> {
    read::running_agents(&place.data(), &place.root.to_string_lossy())
}
