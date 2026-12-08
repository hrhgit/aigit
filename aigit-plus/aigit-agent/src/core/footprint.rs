//! For `aigit agent status`: the paths each directory's session has read
//! (`read`, from `readlog.rs`) and those its change in progress touched
//! (`wrote`, from aigit's change and its newest version), and `--path`,
//! keeping only the directories that read or wrote the given paths. Left
//! for whoever hands out work later; nothing here says anything to an agent.

use super::place::Place;
use super::readlog;
use super::run::{Aigit, git};
use super::state::DirState;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What a directory read and wrote; `Err` when the record could not be
/// read or aigit could not say.
pub struct Footprint {
    pub read: Result<Vec<String>, String>,
    pub wrote: Result<Vec<String>, String>,
}

impl Footprint {
    /// Whether it read or wrote one of `wanted`.
    pub fn touches(&self, wanted: &[String]) -> bool {
        [&self.read, &self.wrote]
            .into_iter()
            .any(|paths| paths.as_ref().is_ok_and(|p| touches(p, wanted)))
    }
}

/// The `--path` values of `args`, relative to the work directory with `/`
/// between parts; `""` stands for the whole work directory. `Err` for a
/// `--path` without a value or a path outside the work directory.
pub fn wanted(place: &Place, args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let given = if arg == "--path" {
            it.next().ok_or("--path 后面要给路径")?.as_str()
        } else if let Some(p) = arg.strip_prefix("--path=") {
            p
        } else {
            continue;
        };
        out.push(one(place, given)?);
    }
    Ok(out)
}

fn one(place: &Place, given: &str) -> Result<String, String> {
    let path = Path::new(given);
    if let Some(rel) = place.relative(path) {
        return Ok(rel);
    }
    let real = |p: &Path| p.canonicalize().ok();
    match real(&place.absolute(path)) {
        Some(p) if Some(&p) == real(&place.root).as_ref() => Ok(String::new()),
        _ => Err(format!("{given} 不在这个工作目录里")),
    }
}

/// Whether a path read or written is one of `wanted`: the same path, under
/// a wanted directory, or a directory a wanted path is under (a search in
/// it).
pub fn touches(paths: &[String], wanted: &[String]) -> bool {
    wanted.iter().any(|w| {
        paths
            .iter()
            .any(|p| w.is_empty() || p == w || under(p, w) || under(w, p))
    })
}

fn under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Each directory's footprint, in the order of `dirs`. aigit is asked
/// once for which change each directory works on, and once per change
/// for its newest version.
pub fn of_all(place: &Place, dirs: &[DirState]) -> Vec<Footprint> {
    let aigit = Aigit::new(&place.root);
    let changes = aigit.json(&["dirs"]).map(|v| changes_by_dir(&v));
    dirs.iter()
        .map(|s| Footprint {
            read: readlog::load(&place.data(), &s.dir, s.session.as_deref()),
            wrote: match &changes {
                Err(e) => Err(e.clone()),
                Ok(by_dir) => match change_of(by_dir, &s.dir) {
                    None => Ok(Vec::new()),
                    Some(change) => wrote(place, &aigit, change),
                },
            },
        })
        .collect()
}

/// `aigit dirs`: the change each work directory is on, by its path.
fn changes_by_dir(value: &Value) -> HashMap<PathBuf, Option<String>> {
    value["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let dir = PathBuf::from(d["dir"].as_str()?);
            Some((dir, d["change"].as_str().map(str::to_string)))
        })
        .collect()
}

fn change_of<'a>(by_dir: &'a HashMap<PathBuf, Option<String>>, dir: &str) -> Option<&'a str> {
    let dir = Path::new(dir);
    let found = by_dir.get(dir).or_else(|| {
        let real = dir.canonicalize().ok()?;
        by_dir
            .iter()
            .find(|(d, _)| d.canonicalize().ok().as_ref() == Some(&real))
            .map(|(_, c)| c)
    });
    found?.as_deref()
}

/// The paths the change's newest version changed from its base. A change
/// with no version yet touched nothing.
fn wrote(place: &Place, aigit: &Aigit, change: &str) -> Result<Vec<String>, String> {
    let shown = aigit.json(&["show", change])?;
    let version = &shown["version"];
    let (Some(base), Some(commit)) = (version["base"].as_str(), version["commit"].as_str()) else {
        return Ok(Vec::new());
    };
    let out = git(
        &place.root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            base,
            commit,
            "--",
        ],
    )?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::touches;

    #[test]
    fn same_path_below_or_above_touches() {
        let read = vec!["src/a.rs".to_string(), "docs".to_string()];
        let want = |w: &str| touches(&read, &[w.to_string()]);
        assert!(want("src/a.rs"));
        assert!(want("src"));
        assert!(want("docs/x.md"));
        assert!(want(""));
        assert!(!want("src/a.rs.bak"));
        assert!(!want("sr"));
        assert!(!want("crates"));
        assert!(!touches(&[], &["".to_string()]));
    }
}
