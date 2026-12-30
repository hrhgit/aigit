//! With `aigit-test.narrow`, `aigit test exec` may run less than it was told.
//! It leaves a receipt of what it ran, and the check is judged by that.
use super::state::{LandingTrack, insert_bounded};
use crate::contract::Tool;
use crate::core::{check_cmd, place::Place, state::DirState};
use serde::Deserialize;

#[derive(Deserialize)]
struct Receipt {
    run_id: String,
    asked: Vec<String>,
    ran: Option<Vec<String>>,
}

pub(super) enum Ran {
    AsAsked,
    /// The same call, with the command that really ran.
    Instead(Box<Tool>),
    /// Nothing ran, or another command in this directory was narrowed as well.
    Unclear,
}

fn read(place: &Place) -> Option<Receipt> {
    let file = std::fs::File::open(place.gitdir.join("aigit-test-exec.json")).ok()?;
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

pub(super) fn start(track: &mut LandingTrack, place: &Place, tool: &Tool, key: &str) {
    if tool.command.as_deref().is_some_and(|c| c.contains("test")) {
        let before = read(place).map(|r| r.run_id).unwrap_or_default();
        insert_bounded(&mut track.exec_starts, key.to_owned(), before);
    }
}

pub(super) fn result(state: &mut DirState, place: &Place, tool: &Tool, key: &str) -> Ran {
    if tool.background == Some(true) {
        return Ran::AsAsked;
    }
    let Some(before) = state.landing.exec_starts.remove(key) else {
        return Ran::AsAsked;
    };
    let Some(receipt) = read(place).filter(|receipt| receipt.run_id != before) else {
        return Ran::AsAsked;
    };
    let command = receipt.ran.and_then(|ran| {
        check_cmd::with_words_replaced(tool.command.as_deref()?, &receipt.asked, &ran)
    });
    command.map_or(Ran::Unclear, |command| {
        Ran::Instead(Box::new(Tool {
            command: Some(command),
            ..tool.clone()
        }))
    })
}
