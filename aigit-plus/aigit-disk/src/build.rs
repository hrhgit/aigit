//! Independently published build entries. A tag describes the lock's scope,
//! never its path. Derive both entry and lock from the known directory layout.
use crate::find::{CACHEDIR_TAG_SIGNATURE, CacheCandidate, CacheScope, CacheWhy};
use crate::inuse;
use crate::measure::MeasuredCache;
use aigit_plugin_kit::platform;
use serde::Deserialize;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

const TAG: &str = "CACHEDIR.TAG";
pub(crate) const BUSY: &str = "build_busy";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[serde(rename = "self")]
    Entry,
    Group,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub struct Evidence {
    version: u32,
    lock: Scope,
    pub cost_ns: Option<u64>,
    pub hits: u64,
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn read_tag(path: &Path) -> Option<Evidence> {
    let file = path.join(TAG);
    if !regular(&file) {
        return None;
    }
    let bytes = fs::read(file).ok()?;
    let data = bytes
        .strip_prefix(CACHEDIR_TAG_SIGNATURE)?
        .strip_prefix(b"\n")?;
    let evidence: Evidence = serde_json::from_slice(data).ok()?;
    (evidence.version == 1).then_some(evidence)
}

fn key(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn directories(path: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
}

fn keyed(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(key)
}

pub fn root(common: &Path) -> PathBuf {
    common.join("aigit-build-cache/v1")
}

pub(crate) fn discover(repo: &crate::Repo, caches: &mut Vec<CacheCandidate>) {
    let common = repo.common_dir.as_path();
    let base = root(common);
    if ![common, &common.join("aigit-build-cache"), &base]
        .iter()
        .all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
    {
        return;
    }
    let history = crate::state::read(&repo.state_path())
        .ok()
        .flatten()
        .unwrap_or_default()
        .build_evictions;
    for language in directories(&base) {
        for slot in directories(&language).filter(|p| keyed(p)) {
            let lock = slot.with_extension("lock");
            if !regular(&lock) {
                continue;
            }
            let mut add = |path: PathBuf, evidence| {
                caches.push(CacheCandidate {
                    scope: CacheScope::Build {
                        lock: lock.clone(),
                        evidence,
                        repeated: history.get(path.to_string_lossy().as_ref()) == Some(&true),
                    },
                    path,
                    why: CacheWhy::Tag,
                    is_symlink: false,
                    has_worktree: false,
                    locked: false,
                    protection: None,
                })
            };
            if let Some(tag) = read_tag(&slot) {
                if tag.lock == Scope::Entry {
                    add(slot, tag);
                }
                continue;
            }
            let group = directories(&slot).flat_map(|dir| {
                if dir.file_name().is_some_and(|n| n == "links") {
                    directories(&dir).collect::<Vec<_>>()
                } else {
                    vec![dir]
                }
            });
            for path in group.filter(|p| keyed(p)) {
                if let Some(tag) = read_tag(&path)
                    && tag.lock == Scope::Group
                {
                    add(path, tag);
                }
            }
        }
    }
}

/// Every published directory is flat. Reject a mixed directory instead of
/// treating arbitrary additions, subdirectories or links as compiler output.
fn complete(path: &Path) -> Option<()> {
    let mut files = HashSet::new();
    for entry in fs::read_dir(path).ok()? {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
        files.insert(entry.file_name().into_string().ok()?);
    }
    if !files.remove(TAG) {
        return None;
    }
    if files.remove("checksum") {
        let digest = fs::read_to_string(path.join("checksum")).ok()?;
        return (files.len() == 1 && files.contains("program") && key(digest.trim())).then_some(());
    }
    if !files.remove("record.json") {
        return None;
    }
    let record: Value = serde_json::from_slice(&fs::read(path.join("record.json")).ok()?).ok()?;
    if let Some(digest) = record["digest"].as_str() {
        return (files.len() == 1 && files.contains("program") && key(digest)).then_some(());
    }
    let outputs = record["digest"].as_object()?;
    if outputs.is_empty() && !record["shared"].as_str().is_some_and(key) {
        return None;
    }
    (files.len() == outputs.len()
        && outputs
            .iter()
            .all(|(file, hash)| files.contains(file) && hash.as_str().is_some_and(key)))
    .then_some(())
}

/// Probe without creating files even in preview. The live sweep keeps this
/// handle until the old generation has been detached.
pub(crate) fn acquire(candidate: &CacheCandidate) -> Result<Option<File>, &'static str> {
    let CacheScope::Build { lock, .. } = &candidate.scope else {
        return Ok(None);
    };
    if !regular(lock) {
        return Err(inuse::REASON_CHANGED);
    }
    let file = File::open(lock).map_err(|_| inuse::REASON_CHANGED)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(BUSY),
        Err(_) => return Err(inuse::REASON_CHANGED),
    }
    if !platform::same_inode(&file, lock).unwrap_or(false) || !matches_entry(candidate) {
        return Err(inuse::REASON_CHANGED);
    }
    Ok(Some(file))
}

pub(crate) fn matches_entry(candidate: &CacheCandidate) -> bool {
    let CacheScope::Build { evidence, .. } = &candidate.scope else {
        return true;
    };
    read_tag(&candidate.path) == Some(*evidence) && complete(&candidate.path).is_some()
}

#[derive(Clone, Copy)]
struct Price {
    work: u128,
    bytes: u64,
    repeated: bool,
}

impl Price {
    fn compare(self, other: Self, room: u64) -> Ordering {
        let retain = |p: Self| p.repeated && p.work > 0 && p.bytes <= room;
        let (x, y) = (self.work, other.work);
        let (p, q) = (
            u128::from(self.bytes.max(1)),
            u128::from(other.bytes.max(1)),
        );
        // Compare exact ratios without overflowing the intermediate products.
        retain(self)
            .cmp(&retain(other))
            .then_with(|| (x / p).cmp(&(y / q)))
            .then_with(|| ((x % p) * q).cmp(&((y % q) * p)))
    }
}

fn shared_output(m: &MeasuredCache) -> Option<PathBuf> {
    // An alias has only a tag and a receipt. The linked executable may be
    // shared by several revisions; charge the bytes and link work only once.
    if m.files != 2 {
        return None;
    }
    let path = &m.candidate.path;
    let file = path.join("record.json");
    if !regular(&file) {
        return None;
    }
    let record: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    let shared = record["shared"].as_str().filter(|name| key(name))?;
    Some(path.parent()?.join("links").join(shared))
}

/// Preserve the original positions of unpriced caches. Fill the priced
/// positions in order of increasing expected rebuild work per byte.
pub(crate) fn order<T>(
    items: &mut [T],
    measured: impl Fn(&T) -> &MeasuredCache,
    cfg: &crate::config::Config,
    tracker: &crate::space::SpaceTracker,
) {
    items.sort_by(|left, right| {
        let (a, b) = (measured(left), measured(right));
        a.written
            .cmp(&b.written)
            .then_with(|| a.candidate.path.cmp(&b.candidate.path))
    });
    let mut prices = HashMap::new();
    let mut aliases = HashMap::new();
    let mut slots = Vec::new();
    let mut total = 0u64;
    let mut measured_bytes = 0u64;
    for (index, m) in items.iter().map(&measured).enumerate() {
        total += m.bytes;
        let CacheScope::Build {
            evidence, repeated, ..
        } = &m.candidate.scope
        else {
            continue;
        };
        let Some(ns) = evidence.cost_ns else { continue };
        slots.push(index);
        let path = &m.candidate.path;
        measured_bytes += m.bytes;
        prices.insert(
            path,
            Price {
                work: u128::from(ns) * (1 + u128::from(evidence.hits)),
                bytes: m.bytes,
                repeated: *repeated,
            },
        );
        if let Some(link) = shared_output(m) {
            aliases.insert(path, link);
        }
    }
    if slots.len() < 2 {
        return;
    }
    for (alias, link) in &aliases {
        let part = prices[alias];
        if let Some(price) = prices.get_mut(link) {
            price.work = price.work.saturating_add(part.work);
            price.bytes += part.bytes;
            price.repeated |= part.repeated;
        }
    }
    let project_debt = tracker
        .project
        .as_ref()
        .zip(cfg.max_project_size)
        .map_or(0, |(u, max)| u.bytes.saturating_sub(max));
    let cache_debt = total.saturating_sub(cfg.max_size.unwrap_or(u64::MAX));
    let room = measured_bytes.saturating_sub(project_debt.max(cache_debt));
    let mut priced: Vec<_> = slots
        .iter()
        .map(|&i| {
            let path = &measured(&items[i]).candidate.path;
            let mut price = prices[path];
            if let Some(link) = aliases.get(path) {
                if let Some(whole) = prices.get(link) {
                    price = *whole;
                } else if !link.is_dir() {
                    price.work = 0;
                }
            }
            (i, price)
        })
        .collect();
    // The input is already in age and path order, including ties.
    priced.sort_by(|a, b| a.1.compare(b.1, room));
    let mut positions: Vec<_> = (0..items.len()).collect();
    for ((index, _), slot) in priced.into_iter().zip(slots) {
        positions[index] = slot;
    }
    for i in 0..items.len() {
        while positions[i] != i {
            let to = positions[i];
            positions.swap(i, to);
            items.swap(i, to);
        }
    }
}
