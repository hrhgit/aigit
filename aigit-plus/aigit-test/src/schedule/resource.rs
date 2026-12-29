//! Resolve conflicts before a job takes a machine slot. Worker and shared
//! locks remain authoritative, including for holders outside this queue.

use super::{Job, State};
use crate::state::WorkerLock;
use crate::{Result, git::Repo};
use aigit_plugin_kit::{fsutil, git};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "policy.rs"]
mod policy;

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Resource {
    Worker(PathBuf),
    Shared(PathBuf),
    Build(String),
    Worktree(String),
}

impl Resource {
    pub(super) fn initial(
        dir: &Path,
        source: &str,
        argv: Option<&[OsString]>,
    ) -> Result<Option<Self>> {
        match source {
            "fast" | "_fast" => {
                let fast = Repo::discover(dir)?.state_dir.join("fast");
                Ok(Some(Self::Worker(fast)))
            }
            "run" => Ok(Some(Self::Worker(Repo::discover(dir)?.state_dir))),
            "exec" => {
                let args = argv.unwrap_or_default().iter().map(OsString::as_os_str);
                let cargo = is_cargo(args.clone());
                if !cargo && !worktree_command(args.clone()) {
                    return Ok(None);
                }
                let root = git::discover_dirs(dir, false)
                    .ok()
                    .and_then(|dirs| dirs.worktree);
                let root = root.as_deref().unwrap_or(dir);
                if !cargo {
                    return Ok(Some(worktree(root)));
                }
                let target = target_arg(args).or_else(|| std::env::var_os("CARGO_TARGET_DIR"));
                Ok(Some(build(dir, root, target)))
            }
            _ => Ok(None),
        }
    }

    // Configured commands run through a shell or readfs. Use their actual
    // execution directory and environment, including the fast runner's override.
    pub(super) fn configured(cmd: &Command, description: &str) -> Self {
        let dir = cmd.get_current_dir().expect("test command has a directory");
        let words = literal_args(description).unwrap_or_default();
        let args = words.iter().map(OsString::as_os_str);
        if worktree_command(args.clone()) {
            return worktree(dir);
        }
        let explicit = is_cargo(args.clone()).then(|| target_arg(args)).flatten();
        let target = explicit.or_else(|| {
            cmd.get_envs()
                .find(|(name, _)| *name == "CARGO_TARGET_DIR")
                .map_or_else(
                    || std::env::var_os("CARGO_TARGET_DIR"),
                    |(_, v)| v.map(OsStr::to_owned),
                )
        });
        build(dir, dir, target)
    }

    fn available(&self) -> Result<bool> {
        match self {
            Self::Worker(dir) => WorkerLock::available(dir),
            Self::Shared(path) => Ok(!fsutil::probe_lock_busy(path)?),
            Self::Build(_) | Self::Worktree(_) => Ok(true),
        }
    }
}

/// Only literal arguments of a single shell command. Never extract a target
/// from a later pipeline stage or try to evaluate expansions in the queue.
fn literal_args(script: &str) -> Option<Vec<OsString>> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = script.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (None, ' ' | '\t') => {
                if started {
                    args.push(std::mem::take(&mut word).into());
                    started = false;
                }
                continue;
            }
            (None, '\'' | '"') => quote = Some(ch),
            (Some(open), _) if open == ch => quote = None,
            (Some('\''), _) => word.push(ch),
            (_, '$' | '`') => return None,
            (None, _) if "\n|&;()<>*?[#~{}".contains(ch) => return None,
            (_, '\\') => {
                let escaped = chars.next()?;
                if escaped == '\n' {
                    return None;
                }
                if quote.is_some() && !matches!(escaped, '"' | '\\' | '$' | '`') {
                    word.push('\\');
                }
                word.push(escaped);
            }
            _ => word.push(ch),
        }
        started = true;
    }
    if started {
        args.push(word.into());
    }
    quote.is_none().then_some(args)
}

fn program(arg: &OsStr) -> Option<&str> {
    let name = Path::new(arg).file_name()?.to_str()?;
    Some(name.strip_suffix(".exe").unwrap_or(name))
}

fn worktree_command<'a>(mut args: impl Iterator<Item = &'a OsStr>) -> bool {
    match args.next().and_then(program) {
        Some("make" | "ninja" | "pytest") => true,
        Some("go" | "lake" | "npm" | "pnpm" | "yarn") => matches!(
            args.next().and_then(OsStr::to_str),
            Some("build" | "test" | "run" | "check")
        ),
        _ => false,
    }
}

fn worktree(dir: &Path) -> Resource {
    Resource::Worktree(fsutil::dir_key(dir).to_string_lossy().into_owned())
}

fn is_cargo<'a>(mut args: impl Iterator<Item = &'a OsStr>) -> bool {
    match args.next().and_then(program) {
        Some("cargo-nextest") => {
            return args.next() == Some(OsStr::new("nextest"))
                && args.next() == Some(OsStr::new("run"));
        }
        Some("cargo") => {}
        _ => return false,
    }
    args.take_while(|arg| *arg != "--").any(|arg| {
        matches!(
            arg.to_str(),
            Some(
                "build" | "b" | "check" | "c" | "test" | "t" | "clippy" | "bench"
                    | "run" | "r" | "doc" | "rustc" | "rustdoc" | "nextest" | "clean"
            )
        )
    })
}

fn target_arg<'a>(args: impl Iterator<Item = &'a OsStr>) -> Option<OsString> {
    let mut args = args.take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        if arg == "--target-dir" {
            return args.next().map(OsStr::to_owned);
        }
        if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--target-dir=")) {
            return Some(path.into());
        }
    }
    None
}

fn build(dir: &Path, root: &Path, target: Option<OsString>) -> Resource {
    let path = match target {
        Some(path) => fsutil::dir_key(dir).join(path),
        None => fsutil::dir_key(root).join("target"),
    };
    Resource::Build(fsutil::dir_key(&path).to_string_lossy().into_owned())
}

/// The caller can be registering, polling or switching resources. Use its
/// current request in place of the saved one, including on the first pass.
pub(super) fn can_start(job: &Job, jobs: &[Job], limit: usize) -> Result<bool> {
    let mut resources = Reservations::default();
    let others = jobs.iter().filter(|other| other.id != job.id);
    for child in others.clone().chain([job]) {
        if let Some(parent) = child.parent.as_deref() {
            resources.children.entry(parent).or_default().push(child);
        }
    }
    // Every running root has a place. Only a running leaf is using it.
    let mut places = HashSet::new();
    let mut active = HashSet::new();
    let mut waiting = Vec::new();
    for other in others {
        if other.state == State::Waiting {
            waiting.push(other);
            continue;
        }
        places.insert(&other.root);
        let parent = resources.children.contains_key(other.id.as_str());
        if !parent {
            active.insert(&other.root);
        }
        if let Some(resource) = &other.resource {
            if parent && matches!(resource, Resource::Build(_) | Resource::Worktree(_)) {
                resources.parents.entry(resource).or_default().push(other);
            } else {
                resources.busy.insert(resource);
            }
        }
    }
    waiting.insert(
        waiting.partition_point(|other| other.order < job.order),
        job,
    );

    // All live controllers must agree on who owns the next slot. An older
    // controller still polls in ticket order and can otherwise wait forever
    // for the very job that has reserved its place for that controller.
    let rank = job.submitted_at_ms != 0 && jobs.iter().all(|entry| entry.submitted_at_ms != 0);
    // Keep ticket order among nested calls and continuations. If every
    // child is blocked, a job resuming between steps can borrow the unused
    // slot. Only such jobs can already own a needed lock.
    let mut deferred = Vec::new();
    let mut fresh = Vec::new();
    for other in waiting {
        // Planning a local selection alone does not make the first command
        // a continuation. A real lock holder may need to unblock a child.
        if rank
            && other.parent.is_none()
            && other.held_locks.is_empty()
            && other.timing.started_at_ms.is_none()
        {
            fresh.push(other);
            continue;
        }
        let continuing = other.state == State::Running || active.contains(&other.root);
        let has_place = places.len() < limit || places.contains(&other.root);
        if limit != 0 && !continuing && (active.len() >= limit || !has_place) {
            if other.started && active.len() < limit {
                deferred.push(other);
            } else if other.id == job.id {
                return Ok(false);
            }
            continue;
        }
        if other.id == job.id {
            return resources.reserve(job);
        }
        // An inaccessible checkout is reported by its own caller.
        if resources.reserve(other).unwrap_or(false) {
            active.insert(&other.root);
            places.insert(&other.root);
        }
    }
    for other in deferred {
        if active.len() >= limit && !active.contains(&other.root) {
            continue;
        }
        if other.id == job.id {
            return resources.reserve(job);
        }
        if resources.reserve(other).unwrap_or(false) {
            active.insert(&other.root);
        }
    }
    let slots = if limit == 0 {
        fresh.len()
    } else {
        limit.saturating_sub(places.len())
    };
    if slots == 0 || fresh.is_empty() {
        return Ok(false);
    }
    if fresh.len() == 1 {
        return resources.reserve(job);
    }
    // Count the root once, even when several children are using its place.
    let occupants = jobs.iter().filter(|other| places.contains(&other.id));
    policy::can_start(job, fresh, occupants, slots, &mut resources)
}

#[derive(Default)]
struct Reservations<'a> {
    busy: HashSet<&'a Resource>,
    parents: HashMap<&'a Resource, Vec<&'a Job>>,
    children: HashMap<&'a str, Vec<&'a Job>>,
}

impl<'a> Reservations<'a> {
    fn reserve(&mut self, job: &'a Job) -> Result<bool> {
        let Some(resource) = &job.resource else {
            return Ok(true);
        };
        if let Some(owners) = self.parents.get(resource)
            && !owners.iter().all(|owner| self.depends_on(owner, job))
        {
            return Ok(false);
        }
        // Probe each real lock only once per scheduling pass.
        Ok(self.busy.insert(resource) && resource.available()?)
    }

    // Only follow dependencies when competing for a live parent's output.
    // Walking through other outputs covers A waiting for B and B for A.
    fn depends_on(&self, owner: &'a Job, candidate: &Job) -> bool {
        if candidate.parent.is_none() && candidate.held_locks.is_empty() {
            return false;
        }
        let mut pending = vec![owner];
        let mut seen = HashSet::new();
        while let Some(parent) = pending.pop() {
            if !seen.insert(&parent.id) {
                continue;
            }
            for child in self.children.get(parent.id.as_str()).into_iter().flatten() {
                if child.id == candidate.id {
                    return true;
                }
                pending.push(*child);
                if child.state == State::Waiting
                    && let Some(resource) = &child.resource
                {
                    // A paused worker can hold a real lock across requests.
                    if candidate.held_locks.contains(resource) {
                        return true;
                    }
                    if let Some(blockers) = self.parents.get(resource) {
                        pending.extend(blockers.iter().copied());
                    }
                }
            }
        }
        false
    }
}
