//! For `aigit agent status`: the paths each directory's session has read
//! (`read`, from `readlog.rs`) and those its change in progress touched
//! (`wrote`, from aigit's change and its newest version), and `--path`,
//! keeping only the directories that read or wrote the given paths. Left
//! for whoever hands out work later; nothing here says anything to an agent.

use super::place::Place;
use super::readlog;
use super::run::Aigit;
use super::state::{self, DirState};
use aigit_plugin_kit::fsutil::{self, DirMap};
use aigit_plugin_kit::git as kit_git;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum cached immutable `(base, commit) -> changed paths` entries kept on disk.
const MAX_CACHE: usize = 256;
/// Maximum serialized byte size of `wrote-cache.json` (1 MiB, L-11).
const MAX_CACHE_BYTES: usize = 1024 * 1024;
/// Upper bound on concurrent `git diff` workers when warming a cold cache (L-11).
const MAX_DIFF_WORKERS: usize = 8;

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
/// request, and reuses cached immutable `(base, commit)` diffs before running
/// `git diff` in parallel only for uncached pairs.
pub fn of_all(place: &Place, dirs: &[DirState]) -> Vec<Footprint> {
    if dirs.is_empty() {
        return Vec::new();
    }
    let aigit = Aigit::new(&place.root);
    let changes = aigit
        .json(&["dirs"])
        .map(|v| changes_by_dir(&v))
        .map_err(|e| e.to_string());
    let dir_changes: Vec<Result<Option<String>, String>> = dirs
        .iter()
        .map(|s| match &changes {
            Err(e) => Err(e.clone()),
            Ok(by_dir) => Ok(by_dir
                .get(Path::new(&s.dir))
                .and_then(Option::as_deref)
                .map(str::to_string)),
        })
        .collect();
    let unique_ids: Vec<String> = dir_changes
        .iter()
        .filter_map(|c| c.as_ref().ok()?.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let versions = fetch_versions(&aigit, &unique_ids);

    // Collect distinct (base, commit) pairs; look up immutable cache first, and
    // run `git diff` only for uncached pairs.
    let pairs: Vec<(String, String)> = versions
        .values()
        .filter_map(|v| v.as_ref().ok()?.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let data = place.data();
    let cache = load_cache(&data);
    let mut diffs: HashMap<(String, String), Result<Vec<String>, String>> = HashMap::new();
    let mut missing = Vec::new();
    for pair in &pairs {
        let key = cache_key(&pair.0, &pair.1);
        if let Some(files) = cache.get(&key) {
            diffs.insert(pair.clone(), Ok(files.clone()));
        } else {
            missing.push(pair.clone());
        }
    }
    if !missing.is_empty() {
        let fresh = diff_all(&place.root, &missing);
        let mut added: Vec<(String, Vec<String>)> = Vec::new();
        for (pair, res) in fresh {
            if let Ok(files) = &res {
                added.push((cache_key(&pair.0, &pair.1), files.clone()));
            }
            diffs.insert(pair, res);
        }
        if !added.is_empty() {
            save_cache(&data, &added, &pairs);
        }
    }

    dirs.iter()
        .zip(dir_changes)
        .map(|(s, change)| Footprint {
            read: readlog::load(
                &data,
                &s.dir,
                s.session.session_gen,
                s.session.id.as_deref(),
            ),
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

fn cache_path(data: &Path) -> PathBuf {
    state::home(data).join("wrote-cache.json")
}

fn cache_key(base: &str, commit: &str) -> String {
    format!("{base}..{commit}")
}

fn load_cache(data: &Path) -> BTreeMap<String, Vec<String>> {
    fs::read(cache_path(data))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn trim_cache(cache: &mut BTreeMap<String, Vec<String>>, keep: &[(String, String)]) {
    let active: BTreeSet<String> = keep.iter().map(|(b, c)| cache_key(b, c)).collect();
    if cache.len() > MAX_CACHE {
        let victims: Vec<String> = cache
            .keys()
            .filter(|k| !active.contains(*k))
            .take(cache.len().saturating_sub(MAX_CACHE))
            .cloned()
            .collect();
        for k in victims {
            cache.remove(&k);
        }
    }
    let approx_bytes = |c: &BTreeMap<String, Vec<String>>| -> usize {
        c.iter()
            .map(|(k, v)| k.len() + 8 + v.iter().map(|p| p.len() + 3).sum::<usize>())
            .sum()
    };
    while approx_bytes(cache) > MAX_CACHE_BYTES {
        let victim = cache
            .keys()
            .find(|k| !active.contains(*k))
            .or_else(|| cache.keys().next())
            .cloned();
        let Some(victim) = victim else {
            break;
        };
        cache.remove(&victim);
    }
}

fn save_cache(data: &Path, added: &[(String, Vec<String>)], keep: &[(String, String)]) {
    let path = cache_path(data);
    let lock_path = state::home(data).join("wrote-cache.lock");
    // Best-effort lock: skip writing if another concurrent `status` holds it,
    // and reload under the lock before merging so concurrent processes' entries
    // are never clobbered (L-08).
    let Ok(Some(_guard)) = fsutil::try_lock_exclusive(&lock_path) else {
        return;
    };
    let mut merged = load_cache(data);
    for (k, v) in added {
        merged.insert(k.clone(), v.clone());
    }
    trim_cache(&mut merged, keep);
    let Ok(bytes) = serde_json::to_vec(&merged) else {
        return;
    };
    if bytes.len() > MAX_CACHE_BYTES {
        return;
    }
    let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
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
            // 兼容过渡：旧版 `aigit` 不认识 `op: "latest"` 时会返回 `usage:` 错误，
            // 此时才回退到逐条 `aigit show`。其余真实错误（锁超时、数据库损坏、程序
            // 缺失等）直接向上报出，不退化成 N 次串行进程。
            // 删除条件：确认所有已部署的 `aigit` 都包含 `op: "latest"` 后删掉此分支。
            Err(e) if e.is_code("usage") => {
                for id in chunk {
                    let res = aigit
                        .json(&["show", id])
                        .map(|shown| version_pair(&shown["version"]))
                        .map_err(|err| err.to_string());
                    out.insert(id.clone(), res);
                }
            }
            Err(e) => {
                let msg = e.to_string();
                for id in chunk {
                    out.insert(id.clone(), Err(msg.clone()));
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
        many => {
            let next = AtomicUsize::new(0);
            let out = Mutex::new(HashMap::with_capacity(many.len()));
            let workers = many.len().min(MAX_DIFF_WORKERS);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let next = &next;
                    let out = &out;
                    scope.spawn(move || {
                        loop {
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            let Some(pair) = many.get(idx) else {
                                break;
                            };
                            let res = diff_pair(root, &pair.0, &pair.1);
                            if let Ok(mut map) = out.lock() {
                                map.insert(pair.clone(), res);
                            }
                        }
                    });
                }
            });
            out.into_inner().unwrap_or_default()
        }
    }
}

fn diff_pair(root: &Path, base: &str, commit: &str) -> Result<Vec<String>, String> {
    kit_git::diff_names(root, base, commit).map_err(|e| e.message)
}

/// `aigit dirs`: the change each work directory is on, by its path (symlink-aware).
fn changes_by_dir(value: &Value) -> DirMap<Option<String>> {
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

#[cfg(test)]
mod tests {
    use super::{cache_key, load_cache, save_cache, touches};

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

    #[test]
    fn l08_save_cache_reloads_and_merges_under_lock() {
        let root = std::env::temp_dir().join(format!(
            "aigit-agent-footprint-merge-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();

        let p1 = ("b1".to_string(), "c1".to_string());
        let p2 = ("b2".to_string(), "c2".to_string());
        // Writer A persists p1.
        save_cache(
            &data,
            &[(cache_key(&p1.0, &p1.1), vec!["a.rs".into()])],
            std::slice::from_ref(&p1),
        );
        // Writer B computed p2 from an older snapshot and now saves p2;
        // reloading under the lock must preserve p1 alongside p2.
        save_cache(
            &data,
            &[(cache_key(&p2.0, &p2.1), vec!["b.rs".into()])],
            std::slice::from_ref(&p2),
        );

        let merged = load_cache(&data);
        assert_eq!(
            merged.get(&cache_key(&p1.0, &p1.1)),
            Some(&vec!["a.rs".to_string()])
        );
        assert_eq!(
            merged.get(&cache_key(&p2.0, &p2.1)),
            Some(&vec!["b.rs".to_string()])
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
