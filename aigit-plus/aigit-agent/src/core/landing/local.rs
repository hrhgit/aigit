//! Bind a local check to a new result in this worktree. The host supplies
//! success or failure, not the list of blocks (or whether any actually ran).
use super::state::LandingTrack;
use crate::contract::Tool;
use crate::core::{
    check_cmd::{self, CheckRun},
    place::Place,
    record::Step,
    state::DirState,
};
use aigit_plugin_kit::diagnostics::build::System;
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
struct Run {
    run_id: String,
    plan: bool,
    executed: bool,
    workdir: PathBuf,
    base: String,
    passed: bool,
    units: Vec<Unit>,
}

#[derive(Deserialize)]
pub(super) struct Unit {
    pub(super) block: String,
    pub(super) cmd: String,
    pub(super) system: Option<System>,
    passed: bool,
}

fn read(place: &Place) -> Option<Run> {
    let file = std::fs::File::open(place.gitdir.join("aigit-test-local.json")).ok()?;
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

pub(super) fn start(track: &mut LandingTrack, place: &Place, tool: &Tool, key: &str) {
    if !tool.command.as_deref().is_some_and(check_cmd::is_local) {
        return;
    }
    let before = if track.local_starts.is_empty() {
        Some(read(place).map(|r| r.run_id).unwrap_or_default())
    } else {
        for existing in track.local_starts.values_mut() {
            *existing = None;
        }
        None
    };
    track.local_starts.insert(key.to_owned(), before);
}

pub(super) fn result(
    state: &mut DirState,
    place: &Place,
    tool: &Tool,
    key: &str,
    step: &Step,
) -> Option<(CheckRun, Option<Unit>)> {
    if tool.background == Some(true) {
        return None;
    }
    let before = state.landing.local_starts.remove(key)??;
    let base = step
        .snapshot
        .as_ref()
        .and_then(|s| s.base.as_deref())
        .or(state.repo.base.as_deref())?;
    let run = read(place)?;
    if run.plan
        || !run.executed
        || run.run_id == before
        || run.run_id.is_empty()
        || run.base != base
        || !crate::core::place::same_dir(&run.workdir, &place.root)
        || run.passed != tool.ok?
        || run.passed != run.units.iter().all(|unit| unit.passed)
    {
        return None;
    }
    let mut scopes = Vec::new();
    let mut passed_scopes = Vec::new();
    for unit in &run.units {
        let key = check_cmd::local_scope(&unit.block, &unit.cmd);
        if unit.passed == run.passed {
            scopes.push(key);
        } else {
            passed_scopes.push(key);
        }
    }
    let comparison = (run.units.len() == 1)
        .then(|| run.units.into_iter().next())
        .flatten();
    (!scopes.is_empty()).then_some((
        CheckRun {
            scopes,
            passed_scopes,
            failure_proven: true,
        },
        comparison,
    ))
}
