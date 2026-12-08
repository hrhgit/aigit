//! For `aigit agent status`: the paths each directory's session has read
//! (`read`, from `readlog.rs`) and those its change in progress touched
//! (`wrote`, from aigit's change and its newest version), and `--path`,
//! keeping only the directories that read or wrote the given paths. Left
//! for whoever hands out work later; nothing here says anything to an agent.

use super::place::Place;
use super::readlog;
use super::run::{Aigit, git};
use super::state::DirState;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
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
        let given = if arg == "--json" {
            continue;
        } else if arg == "--path" {
            it.next().ok_or("--path 后面要给路径")?.as_str()
        } else if let Some(p) = arg.strip_prefix("--path=") {
            p
        } else {
            return Err(format!("不认识的参数：{arg}"));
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

/// Each directory's footprint, in the order of `dirs`. Asks aigit once for
/// active changes (`dirs`), batches their latest versions with one `latest`
/// request, and diffs unique `(base, commit)` pairs in parallel.
pub fn of_all(place: &Place, dirs: &[DirState]) -> Vec<Footprint> {
    let aigit = Aigit::new(&place.root);
    let changes = aigit.json(&["dirs"]).map(|v| changes_by_dir(&v));
    let dir_changes: Vec<Result<Option<String>, String>> = dirs
        .iter()
        .map(|s| match &changes {
            Err(e) => Err(e.clone()),
            Ok(by_dir) => Ok(change_of(by_dir, &s.dir).map(str::to_string)),
        })
        .collect();
    let unique_ids: Vec<String> = dir_changes
        .iter()
        .filter_map(|c| c.as_ref().ok()?.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let versions = fetch_versions(&aigit, &unique_ids);

    // Collect distinct (base, commit) pairs to diff, running in parallel when > 1.
    let pairs: Vec<(String, String)> = versions
        .values()
        .filter_map(|v| v.as_ref().ok()?.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let diffs = diff_all(&place.root, &pairs);

    dirs.iter()
        .zip(dir_changes)
        .map(|(s, change)| Footprint {
            read: readlog::load(&place.data(), &s.dir, s.session.as_deref()),
            wrote: match change {
                Err(e) => Err(e),
                Ok(None) => Ok(Vec::new()),
                Ok(Some(id)) => match versions.get(&id) {
                    Some(Ok(Some(pair))) => {
                        diffs.get(pair).cloned().unwrap_or_else(|| Ok(Vec::new()))
                    }
                    Some(Ok(None)) => Ok(Vec::new()),
                    Some(Err(e)) => Err(e.clone()),
                    None => Ok(Vec::new()),
                },
            },
        })
        .collect()
}

/// Fetch `(base, commit)` of the newest version for each change in `ids` via
/// batched `op: "latest"` requests (falling back to `show` on older `aigit`).
fn fetch_versions(
    aigit: &Aigit,
    ids: &[String],
) -> HashMap<String, Result<Option<(String, String)>, String>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    for chunk in ids.chunks(200) {
        match aigit.request(&json!({"op": "latest", "ids": chunk})) {
            Ok(resp) => {
                for item in resp["changes"].as_array().into_iter().flatten() {
                    let Some(id) = item["id"].as_str() else {
                        continue;
                    };
                    if item["ok"] != Value::Bool(true) {
                        let code = item["error"].as_str().unwrap_or("error");
                        let msg = item["message"].as_str().unwrap_or("");
                        out.insert(id.to_string(), Err(format!("{code}: {msg}")));
                        continue;
                    }
                    out.insert(id.to_string(), Ok(version_pair(&item["version"])));
                }
            }
            Err(_) => {
                for id in chunk {
                    let res = aigit
                        .json(&["show", id])
                        .map(|shown| version_pair(&shown["version"]));
                    out.insert(id.clone(), res);
                }
            }
        }
    }
    out
}

fn version_pair(version: &Value) -> Option<(String, String)> {
    let base = version["base"].as_str()?;
    let commit = version["commit"].as_str()?;
    Some((base.to_string(), commit.to_string()))
}

fn diff_all(
    root: &Path,
    pairs: &[(String, String)],
) -> HashMap<(String, String), Result<Vec<String>, String>> {
    match pairs {
        [] => HashMap::new(),
        [one] => HashMap::from([(one.clone(), diff_pair(root, &one.0, &one.1))]),
        many => std::thread::scope(|scope| {
            let handles: Vec<_> = many
                .iter()
                .map(|pair| scope.spawn(move || (pair.clone(), diff_pair(root, &pair.0, &pair.1))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        }),
    }
}

fn diff_pair(root: &Path, base: &str, commit: &str) -> Result<Vec<String>, String> {
    let out = git(
        root,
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
