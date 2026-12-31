//! What reusing test results would have done, measured without doing it.
//!
//! Every outermost `aigit run` still runs in full. Next to its result this keeps a
//! fingerprint of the files of each package, so that repeats, and runs whose
//! changes lie elsewhere, can be counted afterwards and checked against what
//! the tests really said. Nothing here decides whether a test runs.

mod repeats;
mod store;

pub use repeats::{Report, report};
pub(crate) use store::Run;

use crate::fingerprint::{self, Seen};
use crate::{Error, Result, launch, now_ms, state};
use aigit_plugin_kit::git::{self, Git, RepoDirs};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Names with a short digest each.
type Parts = BTreeMap<String, String>;

/// A directory with one of these is a package of its own.
const MANIFESTS: [&str; 4] = ["Cargo.toml", "package.json", "pyproject.toml", "go.mod"];

/// Look at the files just before `command` starts. `None` when switched off.
pub(crate) fn before(dir: &Path, command: &[String], key: &str) -> Result<Option<Run>> {
    let dirs = match git::discover_dirs(dir, false) {
        Ok(dirs) if dirs.worktree.is_some() => dirs,
        _ => return Ok(None),
    };
    if !Git::discover(dir, false)?.config_bool("aigit-test.shadow", true)? {
        return Ok(None);
    }
    let files = match look(&dirs) {
        Ok(files) => files,
        Err(e) => {
            failed(&e);
            return Ok(None);
        }
    };
    let mut seen = Command::new("");
    aigit_plugin_kit::test_env::isolate_test_env(&mut seen);
    let environment = launch::environment(&seen)
        .into_iter()
        .map(|(name, value)| {
            let digest = short(blake3::hash(value.as_encoded_bytes()));
            (name.to_string_lossy().into_owned(), digest)
        })
        .collect();
    Ok(Some(Run {
        command_key: key.to_owned(),
        command: command.join(" "),
        environment,
        files,
        started_at_ms: now_ms(),
        run_ms: 0,
        exit_code: 0,
        moved: false,
    }))
}

/// Nothing is kept of a command that was interrupted or never started.
pub(crate) fn after(mut run: Run, dir: &Path, code: i32, run_ms: u64) -> Result<()> {
    run.moved = look(&git::discover_dirs(dir, false)?)? != run.files;
    run.exit_code = code;
    run.run_ms = run_ms;
    store::save(&state::user_dir()?, &run)
}

pub(crate) fn failed(e: &Error) {
    aigit_plugin_kit::note!(e.code, "这次测试没留下影子记录：{e}");
}

/// One digest per package, and one per top directory for files outside of any,
/// marked with a trailing slash.
fn look(dirs: &RepoDirs) -> Result<Parts> {
    let listed = fingerprint::list(dirs)?;
    let listed: Vec<&str> = listed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(std::str::from_utf8)
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| Error::new("file_name", "有文件名不是 UTF-8"))?;
    let root = dirs.worktree.as_deref().unwrap_or(Path::new(""));
    let paths: Vec<PathBuf> = listed.iter().map(|path| root.join(path)).collect();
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
    for ((name, path), seen) in listed.iter().zip(&paths).zip(seen) {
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
    Ok(parts
        .into_iter()
        .map(|(name, hasher)| (name, short(hasher.finalize())))
        .collect())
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
