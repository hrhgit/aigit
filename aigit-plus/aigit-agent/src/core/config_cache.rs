//! Disk cache for `aigit-agent.*` git config under `<data>/agent/config-cache.json`.
//!
//! Each cache entry stores `(path, exists, size, mtime, inode)` stamps of every
//! origin, candidate, and included config file plus the resolved `git` binary.
//! On the hook hot path, a cache hit only `stat`s those files (0 `git` processes).

use super::config::{Config, parse_bool};
use super::delivery::premise::Wait;
use super::state;
use crate::platform;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{ConfigOriginEntry, RepoDirs};
use aigit_plugin_kit::platform as kit_platform;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const CACHE_FORMAT: u32 = 2;
const MAX_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    path: String,
    exists: bool,
    len: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    inode: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredConfig {
    checks: Vec<String>,
    turn_end_wait_secs: u64,
    idle_steps: u32,
    alarm_after: u64,
    confirm_wait: u64,
    check_wait: u64,
    wake: bool,
    background_hold: u64,
    foreground_hold: u64,
}

impl From<&Config> for StoredConfig {
    fn from(c: &Config) -> Self {
        Self {
            checks: c.checks.clone(),
            turn_end_wait_secs: c.turn_end_wait.as_secs(),
            idle_steps: c.idle_steps,
            alarm_after: c.alarm_after,
            confirm_wait: c.wait.confirm,
            check_wait: c.wait.check,
            wake: c.wake,
            background_hold: c.background_hold,
            foreground_hold: c.foreground_hold,
        }
    }
}

impl From<StoredConfig> for Config {
    fn from(s: StoredConfig) -> Self {
        Self {
            checks: s.checks,
            turn_end_wait: Duration::from_secs(s.turn_end_wait_secs),
            idle_steps: s.idle_steps,
            alarm_after: s.alarm_after,
            wait: Wait {
                confirm: s.confirm_wait,
                check: s.check_wait,
            },
            wake: s.wake,
            background_hold: s.background_hold,
            foreground_hold: s.foreground_hold,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CacheEntry {
    git_exe: FileStamp,
    files: Vec<FileStamp>,
    config: StoredConfig,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DiskCache {
    format: u32,
    entries: BTreeMap<String, CacheEntry>,
}

fn cache_path(data: &Path) -> PathBuf {
    state::home(data).join("config-cache.json")
}

fn cache_lock_path(data: &Path) -> PathBuf {
    state::home(data).join("config-cache.lock")
}

pub(super) fn cache_slot_key(dirs: &RepoDirs) -> String {
    let mut raw = String::new();
    raw.push_str(&dirs.git_dir.to_string_lossy());
    raw.push('\0');
    if let Some(wt) = &dirs.worktree {
        raw.push_str(&wt.to_string_lossy());
    }
    for var in [
        "HOME",
        "XDG_CONFIG_HOME",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
    ] {
        raw.push('\0');
        raw.push_str(var);
        raw.push('=');
        if let Some(v) = std::env::var_os(var) {
            raw.push_str(&v.to_string_lossy());
        }
    }
    format!("{:016x}", aigit_plugin_kit::util::fnv1a64(raw.as_bytes()))
}

fn stat_stamp(path: &Path) -> FileStamp {
    let key = path.to_string_lossy().into_owned();
    let Ok(meta) = fs::metadata(path) else {
        return FileStamp {
            path: key,
            exists: false,
            len: 0,
            mtime_secs: 0,
            mtime_nanos: 0,
            inode: 0,
        };
    };
    let (mtime_secs, mtime_nanos) = meta
        .modified()
        .ok()
        .map(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                (-(d.as_secs() as i64), d.subsec_nanos())
            }
        })
        .unwrap_or((0, 0));
    FileStamp {
        path: key,
        exists: true,
        len: meta.len(),
        mtime_secs,
        mtime_nanos,
        inode: kit_platform::file_inode(&meta),
    }
}

fn stamp_matches(expected: &FileStamp) -> bool {
    stat_stamp(Path::new(&expected.path)) == *expected
}

fn resolve_git_exe() -> Option<PathBuf> {
    kit_platform::resolve_program(kit_platform::git_program())
}

fn collect_watched_paths(dirs: &RepoDirs, entries: &[ConfigOriginEntry]) -> Vec<PathBuf> {
    let base_cwd = dirs.worktree.as_deref().unwrap_or(&dirs.git_dir);
    let mut set = BTreeSet::new();

    for entry in entries {
        if let Some(p) = entry.file_path() {
            let abs = if p.is_absolute() { p } else { base_cwd.join(p) };
            if abs != Path::new("/dev/null") {
                set.insert(abs.clone());
            }
            let is_include = entry.key == "include.path"
                || (entry.key.starts_with("includeif.") && entry.key.ends_with(".path"));
            if is_include && let Some(target) = resolve_include_target(&abs, entry.value.trim()) {
                set.insert(target);
            }
        }
    }

    set.insert(dirs.common_dir.join("config"));
    set.insert(dirs.git_dir.join("config.worktree"));
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global.is_empty() && global != "/dev/null" {
            set.insert(PathBuf::from(global));
        }
    } else if let Some(home) = platform::home_dir() {
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("git")
            .join("config");
        set.insert(xdg);
        set.insert(home.join(".gitconfig"));
    }
    let no_sys = std::env::var_os("GIT_CONFIG_NOSYSTEM")
        .and_then(|v| parse_bool(&v.to_string_lossy()))
        .unwrap_or(false);
    if !no_sys {
        if let Some(sys) = std::env::var_os("GIT_CONFIG_SYSTEM") {
            if !sys.is_empty() && sys != "/dev/null" {
                set.insert(PathBuf::from(sys));
            }
        } else if let Some(etc) = platform::system_git_config() {
            set.insert(etc);
        }
    }

    set.into_iter().collect()
}

fn resolve_include_target(origin_file: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return platform::home_dir().map(|h| h.join(rest));
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        origin_file.parent().map(|dir| dir.join(p))
    }
}

pub(super) fn build_cache_entry(
    dirs: &RepoDirs,
    entries: &[ConfigOriginEntry],
    config: &Config,
) -> Option<CacheEntry> {
    let git_exe_path = resolve_git_exe()?;
    let git_exe = stat_stamp(&git_exe_path);
    if !git_exe.exists {
        return None;
    }
    let files = collect_watched_paths(dirs, entries)
        .into_iter()
        .map(|p| stat_stamp(&p))
        .collect();
    Some(CacheEntry {
        git_exe,
        files,
        config: StoredConfig::from(config),
    })
}

pub(super) fn read_disk_cache(data: &Path, slot_key: &str) -> Option<Config> {
    let bytes = fs::read(cache_path(data)).ok()?;
    let cache: DiskCache = serde_json::from_slice(&bytes).ok()?;
    if cache.format != CACHE_FORMAT {
        return None;
    }
    let entry = cache.entries.get(slot_key)?;
    if !stamp_matches(&entry.git_exe) {
        return None;
    }
    if !entry.files.iter().all(stamp_matches) {
        return None;
    }
    Some(Config::from(entry.config.clone()))
}

pub(super) fn write_disk_cache(data: &Path, slot_key: String, entry: CacheEntry) {
    let lock_path = cache_lock_path(data);
    let Ok(Some(_guard)) = fsutil::try_lock_exclusive(&lock_path) else {
        return;
    };
    let path = cache_path(data);
    let mut cache = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<DiskCache>(&bytes).ok())
        .filter(|c| c.format == CACHE_FORMAT)
        .unwrap_or(DiskCache {
            format: CACHE_FORMAT,
            entries: BTreeMap::new(),
        });
    cache.entries.insert(slot_key, entry);
    while cache.entries.len() > MAX_CACHE_ENTRIES {
        let Some(first) = cache.entries.keys().next().cloned() else {
            break;
        };
        cache.entries.remove(&first);
    }
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
    }
}
