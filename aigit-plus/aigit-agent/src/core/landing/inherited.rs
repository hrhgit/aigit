//! The same evidence must prove a main failure whether it arrived before or
//! after the local check. Never keep raw commands or compiler output in state.
use super::state;
use crate::contract::Tool;
use crate::core::check_cmd::{self, CheckRun};
use crate::core::hook::Call;
use crate::core::place::{Place, same_dir};
use crate::core::snapshot::Snapshot;
use crate::core::state::DirState;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::diagnostics::{Check, Diagnostic, Results, definition};
use aigit_plugin_kit::hash::sha256_hex;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Failure {
    version: String,
    base: String,
    definition: String,
    local_block: bool,
    signature: String,
}

fn signature(command: &str, diagnostics: &[Diagnostic]) -> String {
    let bytes =
        serde_json::to_vec(&(command, diagnostics)).expect("compiler diagnostics serialize");
    sha256_hex(&bytes)
}

fn reports(place: &Place) -> impl Iterator<Item = Results> {
    let dir = place.data().join("test");
    [dir.join("fast/results.json"), dir.join("results.json")]
        .into_iter()
        .filter_map(|file| serde_json::from_slice(&std::fs::read(file).ok()?).ok())
}

impl Failure {
    pub(super) fn capture(
        call: &Call,
        tool: &Tool,
        snap: &Snapshot,
        run: &CheckRun,
    ) -> Option<Self> {
        if call.diagnostics.is_empty() || !same_dir(&call.place.cwd, &call.place.root) {
            return None;
        }
        let cmd = tool.command.as_deref()?.trim();
        let cmd = cmd.strip_prefix("aigit test exec -- ").unwrap_or(cmd);
        let local_block = check_cmd::is_local(cmd);
        // A combined log cannot prove which block emitted each diagnostic.
        let target = if local_block {
            if !run.passed_scopes.is_empty() || run.scopes.len() != 1 {
                return None;
            }
            &run.scopes[0]
        } else {
            cmd
        };
        Some(Self {
            version: snap.version.clone()?,
            base: snap.version_base.as_ref().or(snap.base.as_ref())?.clone(),
            definition: definition(&call.place.root).ok()?,
            local_block,
            signature: signature(target, call.diagnostics),
        })
    }

    fn matches(&self, check: &Check) -> bool {
        if check.passed || check.diagnostics.is_empty() {
            return false;
        }
        let target = if self.local_block {
            let Some(block) = check.block.strip_prefix("block:") else {
                return false;
            };
            check_cmd::local_scope(block, &check.command)
        } else {
            check.command.clone()
        };
        self.signature == signature(&target, &check.diagnostics)
    }

    fn source<'a>(&self, place: &Place, results: &'a Results) -> Option<(&'a str, &'a str)> {
        if results.main != self.base || results.definition != self.definition {
            return None;
        }
        let known = results.checks.iter().find(|check| self.matches(check))?;
        let dir = known.dir.as_deref()?;
        let culprit = known.culprit.as_deref()?;
        if !Path::new(dir).is_dir() || same_dir(Path::new(dir), &place.root) {
            return None;
        }
        Some((culprit, dir))
    }

    pub(super) fn explanation(&self, place: &Place) -> Option<String> {
        reports(place).find_map(|report| {
            let (culprit, dir) = self.source(place, &report)?;
            Some(format!(
                "主干已有相同编译错误，源自 {}，负责目录 {dir}。",
                aigit_plugin_kit::short_id(culprit)
            ))
        })
    }
}

/// Revoke only the exact block imposed by the original failed run. This is
/// not a passing check and cannot clear other packages or trigger a landing.
pub(super) fn recheck(state: &mut DirState, place: &Place, snap: &Snapshot) {
    if state.landing.review.is_empty() || state.repo.change != snap.change {
        return;
    }
    let base = snap.version_base.as_ref().or(snap.base.as_ref());
    let current = std::cell::OnceCell::new();
    for report in reports(place) {
        if Some(&report.main) != base {
            continue;
        }
        let track = &mut state.landing;
        track.review.retain(|scope, failure| {
            if Some(&failure.version) == snap.version.as_ref()
                && failure.source(place, &report).is_some()
                && current
                    .get_or_init(|| definition(&place.root).ok())
                    .as_ref()
                    == Some(&failure.definition)
            {
                track.check_failed.remove(scope);
                return false;
            }
            true
        });
        if !track.has_failed_checks() {
            state::clear_check_failed(state);
            return;
        }
    }
}

/// A diagnosis can arrive after the last turn. Query the live version before
/// taking the state lock, then review the current failures under that lock.
pub(in crate::core) fn review_idle(data: &Path, observed: &DirState) -> Result<(), String> {
    let pending = &observed.landing.review;
    if !pending
        .values()
        .any(|f| Some(&f.version) == observed.repo.version.as_ref())
    {
        return Ok(());
    }
    let Some(place) = Place::locate_at(Path::new(&observed.dir)) else {
        return Ok(());
    };
    if !same_dir(&place.data(), data) {
        return Ok(());
    }
    // Most ticks have no new evidence. Only start the CLI for a likely match,
    // then read the evidence again under the lock in case either side changed.
    let candidate = reports(&place).any(|report| {
        pending
            .values()
            .any(|failure| failure.source(&place, &report).is_some())
    });
    if !candidate {
        return Ok(());
    }
    let status = Client::new(&place.root)
        .status()
        .map_err(|err| err.to_string())?;
    let snap = Snapshot::from(&status);
    let mut locked = crate::core::state::lock_light(data, &observed.dir)?;
    if locked.state.repo.version != snap.version {
        return Ok(());
    }
    let before = locked.state.landing.review.len();
    recheck(&mut locked.state, &place, &snap);
    if locked.state.landing.review.len() != before {
        locked.save(true)?;
    }
    Ok(())
}
