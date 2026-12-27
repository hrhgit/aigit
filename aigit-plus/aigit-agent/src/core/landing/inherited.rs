//! Only an exact match can exempt a check. A red main by itself says nothing
//! about this directory. No plugin lookup on successful or unstructured calls.
use crate::contract::Tool;
use crate::core::check_cmd::{self, CheckRun};
use crate::core::hook::Call;
use crate::core::place::same_dir;
use crate::core::snapshot::Snapshot;
use aigit_plugin_kit::diagnostics::{Results, definition};
use std::path::Path;

pub(super) fn background(
    call: &Call,
    tool: &Tool,
    snap: &Snapshot,
    run: &CheckRun,
) -> Option<String> {
    if call.diagnostics.is_empty() || !same_dir(&call.place.cwd, &call.place.root) {
        return None;
    }
    let base = snap.version_base.as_deref().or(snap.base.as_deref())?;
    let dir = call.place.data().join("test");
    [dir.join("fast/results.json"), dir.join("results.json")]
        .into_iter()
        .find_map(|file| {
            let results: Results = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
            if results.main != base {
                return None;
            }
            explanation(call, tool, &results, run)
        })
}

fn explanation(call: &Call, tool: &Tool, results: &Results, run: &CheckRun) -> Option<String> {
    let cmd = tool.command.as_deref()?.trim();
    let cmd = cmd.strip_prefix("aigit test exec -- ").unwrap_or(cmd);
    // A combined log cannot prove which block emitted each diagnostic.
    let local = check_cmd::is_local(cmd);
    let known = results.checks.iter().find(|c| {
        if c.passed || c.diagnostics != call.diagnostics {
            return false;
        }
        if !local {
            return c.command == cmd;
        }
        let Some(block) = c.block.strip_prefix("block:") else {
            return false;
        };
        run.passed_scopes.is_empty() && run.scopes == [check_cmd::local_scope(block, &c.command)]
    })?;
    let dir = known.dir.as_deref()?;
    let culprit = known.culprit.as_deref()?;
    if !Path::new(dir).is_dir()
        || same_dir(Path::new(dir), &call.place.root)
        || results.definition != definition(&call.place.root).ok()?
    {
        return None;
    }
    Some(format!(
        "主干已有相同编译错误，源自 {}，负责目录 {dir}。",
        aigit_plugin_kit::short_id(culprit)
    ))
}
