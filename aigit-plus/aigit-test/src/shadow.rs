//! What reusing test results would have done, measured without doing it.
//!
//! Every outermost `exec` still runs in full. Next to its result this keeps a
//! fingerprint of the files of each package, so that repeats, and runs whose
//! changes lie elsewhere, can be counted afterwards and checked against what
//! the tests really said. Nothing here decides whether a test runs.

mod repeats;
mod store;

pub use repeats::{Report, report};

use crate::fingerprint::{self, Seen};
use crate::platform::Look;
use crate::schedule::{self, now_ms};
use crate::{Error, Result};
use aigit_plugin_kit::git::{self, Git, RepoDirs};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;
use std::time::Duration;

/// Names with a short digest each.
type Parts = BTreeMap<String, String>;

/// A directory with one of these is a package of its own.
const MANIFESTS: [&str; 4] = ["Cargo.toml", "package.json", "pyproject.toml", "go.mod"];

pub(crate) struct Watch {
    run: store::Run,
    dirs: RepoDirs,
    before: Before,
    after: Option<JoinHandle<Result<store::Run>>>,
}

enum Before {
    Taking(JoinHandle<Result<Option<Snapshot>>>),
    Taken(Snapshot),
    /// Switched off, or the files could not be read.
    Nothing,
}

struct Snapshot {
    parts: Parts,
    /// The files and the directories they are in.
    paths: Vec<PathBuf>,
    looks: Vec<Option<Look>>,
}

impl Watch {
    /// Start looking at the files while the runner gets the rest ready.
    pub(crate) fn begin(dir: &Path, argv: &[OsString], cmd: &Command) -> Option<Self> {
        if schedule::nested() {
            return None;
        }
        let command_key = schedule::test_key()?;
        let dirs = git::discover_dirs(dir, false).ok()?;
        dirs.worktree.as_ref()?;
        let taking = {
            let (dir, dirs) = (dir.to_owned(), dirs.clone());
            std::thread::spawn(move || {
                let on = Git::discover(&dir, false)?.config_bool("aigit-test.shadow", false)?;
                on.then(|| Snapshot::take(&dirs)).transpose()
            })
        };
        let environment = crate::compare::environment(cmd)
            .into_iter()
            .map(|(name, value)| {
                let digest = short(blake3::hash(value.as_encoded_bytes()));
                (name.to_string_lossy().into_owned(), digest)
            })
            .collect();
        Some(Self {
            run: store::Run {
                command_key,
                command: schedule::render_args(argv.iter().map(OsString::as_os_str)),
                environment,
                files: Parts::new(),
                started_at_ms: 0,
                run_ms: 0,
                exit_code: 0,
                moved: false,
            },
            dirs,
            before: Before::Taking(taking),
            after: None,
        })
    }

    /// The command starts next, so its own writes must not be in the picture.
    pub(crate) fn settle(&mut self) {
        if let Before::Taking(taking) = std::mem::replace(&mut self.before, Before::Nothing) {
            match taking.join().expect("looking at files does not panic") {
                Ok(Some(files)) => self.before = Before::Taken(files),
                Ok(None) => {}
                Err(e) => failed(&e),
            }
        }
        self.run.started_at_ms = now_ms();
    }

    pub(crate) fn finish(&mut self, code: i32, elapsed: Duration) {
        let before = std::mem::replace(&mut self.before, Before::Nothing);
        if let Before::Taken(before) = before {
            let dirs = self.dirs.clone();
            let mut run = std::mem::take(&mut self.run);
            run.exit_code = code;
            run.run_ms = elapsed.as_millis() as u64;
            self.after = Some(std::thread::spawn(move || {
                run.moved = before.moved(&dirs)?;
                run.files = before.parts;
                Ok(run)
            }));
        }
    }

    /// Nothing is kept of a command that was interrupted or never started.
    pub(crate) fn save(self) {
        let Some(after) = self.after else {
            return;
        };
        let run = after.join().expect("looking at files does not panic");
        let saved = run.and_then(|run| {
            let home = schedule::home().ok_or_else(|| Error::new("home", "找不到用户目录"))?;
            store::save(&home, &run)
        });
        if let Err(e) = saved {
            failed(&e);
        }
    }
}

fn failed(e: &Error) {
    aigit_plugin_kit::note!(e.code, "这次测试没留下影子记录：{e}");
}

impl Snapshot {
    /// One digest per package, and one per top directory for files outside of
    /// any, marked with a trailing slash.
    fn take(dirs: &RepoDirs) -> Result<Self> {
        let listed = fingerprint::list(dirs)?;
        let listed: Vec<&str> = listed
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(std::str::from_utf8)
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| Error::new("file_name", "有文件名不是 UTF-8"))?;
        let root = dirs.worktree.as_deref().unwrap_or(Path::new(""));
        let mut paths: Vec<PathBuf> = listed.iter().map(|path| root.join(path)).collect();
        let mut store = fingerprint::Store::open();
        let seen = store.look(&paths)?;
        store.save();

        let packages: HashSet<&str> = listed
            .iter()
            .filter_map(|path| path.rsplit_once('/'))
            .filter(|(_, name)| MANIFESTS.contains(name))
            .map(|(dir, _)| dir)
            .collect();
        let mut parts: BTreeMap<String, blake3::Hasher> = BTreeMap::new();
        let mut looks = Vec::with_capacity(paths.len());
        for ((name, path), seen) in listed.iter().zip(&paths).zip(seen) {
            looks.push(seen.as_ref().map(|seen| seen.look));
            // Deleted, but still in the index.
            let Some(Seen { look, digest }) = seen else {
                continue;
            };
            let hasher = parts.entry(part_of(name, &packages)).or_default();
            hasher.update(&(name.len() as u64).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&look.mode.to_le_bytes());
            if look.is_link {
                let target = std::fs::read_link(path)?;
                hasher.update(target.as_os_str().as_encoded_bytes());
            }
            hasher.update(&digest.unwrap_or_default());
        }
        let parents: HashSet<&Path> = paths.iter().filter_map(|path| path.parent()).collect();
        let parents: Vec<PathBuf> = parents.into_iter().map(Path::to_owned).collect();
        looks.extend(fingerprint::looks(&parents)?);
        paths.extend(parents);
        Ok(Self {
            parts: parts
                .into_iter()
                .map(|(name, hasher)| (name, short(hasher.finalize())))
                .collect(),
            paths,
            looks,
        })
    }

    /// A new, removed or renamed file touches its directory. Only then, or when
    /// a known file was written, is it worth listing and reading again.
    fn moved(&self, dirs: &RepoDirs) -> Result<bool> {
        Ok(fingerprint::looks(&self.paths)? != self.looks && Self::take(dirs)?.parts != self.parts)
    }
}

fn part_of(path: &str, packages: &HashSet<&str>) -> String {
    let mut dir = path;
    while let Some((parent, _)) = dir.rsplit_once('/') {
        if packages.contains(parent) {
            return parent.to_owned();
        }
        dir = parent;
    }
    let (top, _) = path.split_once('/').unwrap_or_default();
    format!("{top}/")
}

fn short(hash: blake3::Hash) -> String {
    hash.to_hex()[..16].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_belongs_to_the_innermost_package_or_else_its_top_directory() {
        let packages = HashSet::from(["crates/a", "crates/a/inner"]);
        for (path, part) in [
            ("crates/a/src/lib.rs", "crates/a"),
            ("crates/a/inner/src/x/y.rs", "crates/a/inner"),
            ("crates/ab/src/lib.rs", "crates/"),
            ("docs/core/x.md", "docs/"),
            ("Cargo.lock", "/"),
        ] {
            assert_eq!(part_of(path, &packages), part);
        }
    }
}
