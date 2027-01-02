//! Same-tool attribution from the worktree's files and Cargo package identities.
use super::{cargo_graph, local};
use crate::contract::Tool;
use crate::core::{check_cmd, hook::Call, record::Step, texts};
use aigit_diagnostics_kit::build;
use aigit_plugin_kit::git;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

pub(in crate::core) struct CompilerHint {
    base: String,
    version: Option<String>,
    local_build: Option<(String, build::System)>,
}

impl CompilerHint {
    pub(super) fn capture(
        call: &Call,
        tool: &Tool,
        step: &Step,
        unit: Option<&local::Unit>,
        start_version: Option<&str>,
        start_head: Option<&str>,
    ) -> Option<Self> {
        if !call.replies.context || call.failed_cargo_packages.is_empty() || tool.writes.is_some() {
            return None;
        }
        let snap = step.snapshot.as_ref()?;
        if !snap.from_publish
            || snap.head.as_deref()? != start_head?
            || snap.version.as_deref().unwrap_or_default() != start_version?
        {
            return None;
        }
        let command = tool.command.as_deref()?;
        let local_build = if crate::core::check_cmd::is_local(command) {
            let unit = unit?;
            let system = unit.system.as_ref().filter(|sys| sys.is_known())?;
            Some((unit.cmd.clone(), system.clone()))
        } else {
            None
        };
        let cargo = local_build
            .as_ref()
            .map_or_else(|| check_cmd::without_run(command), |(cmd, _)| cmd);
        if !simple_cargo(cargo) {
            return None;
        }
        let base = if snap.version.is_some() {
            snap.version_base.clone()?
        } else {
            snap.base.clone()?
        };
        Some(Self {
            base,
            version: snap.version.clone(),
            local_build,
        })
    }

    /// Run after releasing the agent's directory state lock. Metadata I/O may
    /// need to wait for Cargo's own cache lock on a cold lookup.
    pub(in crate::core) fn note(&self, call: &Call) -> Option<&'static str> {
        if let Some((command, system)) = &self.local_build
            && !system.matches(&build::system(&call.place.cwd, &[], command))
        {
            return None;
        }
        let mut changed = git::diff_names_at(
            &call.place.repo_dirs(),
            &self.base,
            self.version.as_deref().unwrap_or(&self.base),
        )
        .ok()?;
        // A successful full publish already captured unstaged and untracked
        // files. Also check this directory's own changes already on main.
        changed.extend(landed_paths(call)?);
        if changed
            .iter()
            .any(|path| aigit_diagnostics_kit::cargo::build_input(Path::new(path)))
        {
            return None;
        }
        let graph = cargo_graph::load(&call.place, &self.base)?;
        graph
            .disjoint(call.failed_cargo_packages, &changed)?
            .then_some(texts::COMPILER_HINT)
    }
}

fn simple_cargo(command: &str) -> bool {
    let mut words = command.split_ascii_whitespace();
    words.next() == Some("cargo")
        && matches!(words.next(), Some("check" | "build" | "test" | "clippy"))
        && !command.contains([
            ';', '|', '&', '<', '>', '\n', '`', '$', '\'', '"', '\\', '(', ')',
        ])
        && !words.any(|arg| {
            matches!(
                arg.split('=').next(),
                Some("--config" | "--manifest-path" | "--lockfile-path")
            ) || arg.starts_with("-C")
                || arg.starts_with("-Z")
        })
}

fn landed_paths(call: &Call) -> Option<Vec<String>> {
    let reply = call
        .aigit
        .request(&json!({
            "op": "changes",
            "dir_id": call.place.dir_id()?,
            "with": ["landings"],
        }))
        .ok()?;
    let mut commits = BTreeSet::new();
    for change in reply["changes"].as_array()? {
        for landing in change["landings"].as_array()? {
            commits.insert(landing["main_commit"].as_str()?);
        }
    }
    if commits.is_empty() {
        return Some(Vec::new());
    }
    let mut cmd = git::command_for(&call.place.repo_dirs());
    cmd.args([
        "log",
        "--stdin",
        "--no-walk",
        "--diff-merges=first-parent",
        "--format=",
        "--name-only",
        "--no-ext-diff",
        "--no-renames",
        "--no-relative",
        "-z",
    ]);
    let input = commits.into_iter().collect::<Vec<_>>().join("\n") + "\n";
    let out = git::output(&mut cmd, Some(input.as_bytes())).ok()?;
    if out.code != 0 {
        return None;
    }
    let paths = String::from_utf8(out.stdout).ok()?;
    Some(
        paths
            .split_terminator('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}
