//! Resolve conflicts before a job takes a machine slot. Worker and shared
//! locks remain authoritative, including for holders outside this queue.

use super::{Job, State};
use crate::state::WorkerLock;
use crate::{Result, git::Repo};
use aigit_plugin_kit::{fsutil, git};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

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
        let args = description.split_ascii_whitespace().map(OsStr::new);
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
    if args.next().and_then(program) != Some("cargo") {
        return false;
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

/// Simulate the earlier runnable jobs in ticket order. Reserve each free
/// resource once, even if its first waiter hasn't polled again yet.
pub(super) fn can_start(job: &Job, jobs: &[Job], limit: usize) -> Result<bool> {
    let mut roots = HashSet::new();
    let mut busy = HashSet::new();
    for other in jobs {
        if other.id == job.id || other.state != State::Running {
            continue;
        }
        roots.insert(&other.root);
        if other.root != job.root
            && let Some(resource) = &other.resource
        {
            busy.insert(resource);
        }
    }
    // A live parent can be waiting synchronously for this child. In particular
    // a queued peer must never reserve the parent's build directory ahead of it.
    if roots.contains(&job.root) {
        return eligible(job, &mut busy);
    }
    let mut slots = limit.saturating_sub(roots.len());
    let continuing = job.state == State::Running;
    for other in jobs.iter().take_while(|other| other.order < job.order) {
        if limit != 0 && slots == 0 && !continuing {
            return Ok(false);
        }
        // An inaccessible checkout is reported by its own caller. It must
        // not fail unrelated jobs from another repository.
        if other.state == State::Waiting
            && eligible(other, &mut busy).unwrap_or(false)
            && roots.insert(&other.root)
        {
            slots = slots.saturating_sub(1);
        }
    }
    if limit != 0 && slots == 0 && !continuing {
        return Ok(false);
    }
    eligible(job, &mut busy)
}

fn eligible<'a>(job: &'a Job, busy: &mut HashSet<&'a Resource>) -> Result<bool> {
    let Some(resource) = &job.resource else {
        return Ok(true);
    };
    // Also remember unavailable locks, so a burst of identical wakeups
    // costs one filesystem probe per scheduling pass.
    Ok(busy.insert(resource) && resource.available()?)
}
