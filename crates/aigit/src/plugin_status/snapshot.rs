//! Read the public status snapshot format documented in docs/plugins/status.md.
//! The CLI keeps its own reader. Integration tests compare it with the plugin kit.

use aigit_core::git::{Git, is_id};
use aigit_core::platform;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

type Stamp = Option<(u64, u64)>;

#[derive(Deserialize)]
struct Snapshot {
    format: u32,
    read_at: i64,
    basis: Basis,
    answer: Value,
}

#[derive(Deserialize)]
struct Basis {
    program: (PathBuf, (u64, u64)),
    env: BTreeMap<String, String>,
    refs: BTreeMap<String, Option<String>>,
    files: BTreeMap<PathBuf, Stamp>,
    locks: Vec<IdleLock>,
}

#[derive(Deserialize)]
struct IdleLock {
    path: PathBuf,
    probe_guard: Option<PathBuf>,
}

pub(super) fn read(git: &Git, dir: &Path, executable: &Path) -> Option<Value> {
    if std::env::var_os("AIGIT_NO_SNAPSHOT").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let path = dir.join("status-snapshot.json");
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let now = platform::now();
    (snapshot.format == 2
        && (now - 60..=now).contains(&snapshot.read_at)
        && snapshot.answer.is_object()
        && snapshot.basis.holds(git, executable))
    .then_some(snapshot.answer)
}

impl Basis {
    fn holds(&self, git: &Git, executable: &Path) -> bool {
        executable
            .canonicalize()
            .ok()
            .filter(|path| *path == self.program.0)
            .and_then(|path| fs::metadata(path).ok())
            .is_some_and(|meta| {
                meta.is_file()
                    && (!platform::DEFAULT_FILE_MODE || platform::is_executable(&meta))
                    && stamp(&meta).is_ok_and(|stamp| stamp == self.program.1)
            })
            && self.env == config_env()
            && self.files.iter().all(|(path, was)| {
                path.is_absolute()
                    && match fs::metadata(path) {
                        Ok(meta) => stamp(&meta).is_ok_and(|stamp| Some(stamp) == *was),
                        Err(e) => e.kind() == ErrorKind::NotFound && was.is_none(),
                    }
            })
            && self.refs.iter().all(|(name, was)| {
                name.starts_with("refs/")
                    && Path::new(name)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)))
                    && resolve(git, name) == *was
            })
            && self
                .locks
                .iter()
                .all(|lock| matches!(lock.is_free(), Ok(true)))
    }
}

fn config_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into_owned())))
        .filter(|(k, _)| {
            k.starts_with("GIT_CONFIG") || matches!(k.as_str(), "HOME" | "XDG_CONFIG_HOME")
        })
        .collect()
}

fn stamp(meta: &Metadata) -> io::Result<(u64, u64)> {
    let modified = meta.modified()?.duration_since(UNIX_EPOCH);
    Ok((modified.map_or(0, |d| d.as_nanos() as u64), meta.len()))
}

fn resolve(git: &Git, name: &str) -> Option<String> {
    if git.common.join("reftable").is_dir() {
        let out = git
            .exec(&["rev-parse", "--verify", "--quiet", name], &[], None)
            .ok()?;
        let id = out.stdout.trim();
        return (out.code == 0 && is_id(id)).then(|| id.to_string());
    }
    let mut target = name.to_string();
    for _ in 0..8 {
        let Ok(raw) = fs::read_to_string(git.common.join(&target)) else {
            let packed = fs::read_to_string(git.common.join("packed-refs")).ok()?;
            return packed.lines().find_map(|line| {
                if line.starts_with('#') || line.starts_with('^') {
                    return None;
                }
                let mut parts = line.split_whitespace();
                let (id, name) = (parts.next()?, parts.next()?);
                (name == target && is_id(id)).then(|| id.to_string())
            });
        };
        let raw = raw.trim();
        if let Some(symbolic) = raw.strip_prefix("ref:") {
            target = symbolic.trim().to_string();
        } else {
            return is_id(raw).then(|| raw.to_string());
        }
    }
    None
}

impl IdleLock {
    fn is_free(&self) -> io::Result<bool> {
        let _guard = if let Some(guard) = &self.probe_guard {
            match open_lock(guard)? {
                Some(file) if file.try_lock().is_ok() => Some(file),
                Some(_) => return Ok(false),
                None => return Ok(open_lock(&self.path)?.is_none()),
            }
        } else {
            None
        };
        Ok(open_lock(&self.path)?.is_none_or(|file| file.try_lock().is_ok()))
    }
}

fn open_lock(path: &Path) -> io::Result<Option<File>> {
    if !path.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => File::options().read(true).write(true).open(path).map(Some),
        Ok(_) => Err(ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests;
