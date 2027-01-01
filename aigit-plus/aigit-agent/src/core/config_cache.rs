//! Disk cache for `aigit-agent.*` git config under `<data>/agent/config-cache.json`.
//!
//! Each cache entry stores `(path, exists, size, mtime, inode)` stamps of every
//! origin, candidate, and included config file plus the resolved `git` binary.
//! On the hook hot path, a cache hit only `stat`s those files (0 `git` processes).

use super::config::{Config, parse_bool};
use super::delivery::premise::Wait;
use super::state;
use super::test_queue::TestQueue;
use crate::platform;
use aigit_host_kit::Registry;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{self as kit_git, ConfigOriginEntry, RepoDirs};
use aigit_plugin_kit::platform as kit_platform;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const CACHE_FORMAT: u32 = 8;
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
    turn_start: BTreeMap<String, String>,
    turn_end: BTreeMap<String, String>,
    on_write: BTreeMap<String, String>,
    origin: BTreeMap<String, String>,
    checks: Vec<String>,
    test_queue: TestQueue,
    turn_end_wait_secs: u64,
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
            turn_start: c.turn_start.clone(),
            turn_end: c.turn_end.clone(),
            on_write: c.on_write.clone(),
            origin: c.origin.clone(),
            checks: c.checks.clone(),
            test_queue: c.test_queue.clone(),
            turn_end_wait_secs: c.turn_end_wait.as_secs(),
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
            turn_start: s.turn_start,
            turn_end: s.turn_end,
            on_write: s.on_write,
            origin: s.origin,
            checks: s.checks,
            test_queue: s.test_queue,
            turn_end_wait: Duration::from_secs(s.turn_end_wait_secs),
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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HostRegistryCache {
    git_exe: FileStamp,
    files: Vec<FileStamp>,
    programs: BTreeMap<String, Result<PathBuf, String>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DiskCache {
    format: u32,
    entries: BTreeMap<String, CacheEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hosts: BTreeMap<String, HostRegistryCache>,
}

fn cache_path(data: &Path) -> PathBuf {
    state::home(data).join("config-cache.json")
}

fn cache_lock_path(data: &Path) -> PathBuf {
    state::home(data).join("config-cache.lock")
}

/// Local overrides must bypass both disk caches, including repository discovery.
pub(super) fn disk_cache_dir(resolve: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    if !kit_git::local_config_unchanged() {
        return None;
    }
    resolve().filter(|path| path.is_dir())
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

fn update_disk_cache(data: &Path, mutate: impl FnOnce(&mut DiskCache)) {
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
            hosts: BTreeMap::new(),
        });
    mutate(&mut cache);
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
    }
}

fn insert_bounded<V>(map: &mut BTreeMap<String, V>, key: String, val: V) {
    map.insert(key, val);
    while map.len() > MAX_CACHE_ENTRIES {
        let Some(first) = map.keys().next().cloned() else {
            break;
        };
        map.remove(&first);
    }
}

fn host_slot_key(dirs: &RepoDirs) -> String {
    let mut raw = String::new();
    raw.push_str(&dirs.common_dir.to_string_lossy());
    raw.push('\0');
    raw.push_str(&dirs.git_dir.to_string_lossy());
    format!("{:016x}", aigit_plugin_kit::util::fnv1a64(raw.as_bytes()))
}

fn host_watched_files(dirs: &RepoDirs) -> Vec<FileStamp> {
    let mut files = vec![stat_stamp(&dirs.common_dir.join("config"))];
    let wt_cfg = dirs.git_dir.join("config.worktree");
    if wt_cfg != dirs.common_dir.join("config") {
        files.push(stat_stamp(&wt_cfg));
    }
    files
}

/// Extract repo-local `aigit-agent.host.<id>.path` registrations from a unified
/// `git config --includes --show-scope --show-origin --null --list` pass,
/// matching `git config --local` (`--no-includes`) byte-for-byte: ignores
/// global/system/worktree scopes and `[include]`d files, rejects non-UTF-8
/// values, and flags duplicate keys.
fn local_hosts_from_entries(dirs: &RepoDirs, entries: &[ConfigOriginEntry]) -> Registry {
    let base_cwd = dirs.worktree.as_deref().unwrap_or(&dirs.git_dir);
    let local_config = dirs.common_dir.join("config");
    let local_canon = fs::canonicalize(&local_config).ok();
    let mut programs: BTreeMap<String, Result<PathBuf, String>> = BTreeMap::new();
    for entry in entries {
        if entry.scope != "local" {
            continue;
        }
        let Some(origin_path) = entry.file_path() else {
            continue;
        };
        let abs = if origin_path.is_absolute() {
            origin_path
        } else {
            base_cwd.join(origin_path)
        };
        let is_local_file = abs == local_config
            || local_canon
                .as_deref()
                .is_some_and(|lc| fs::canonicalize(&abs).ok().as_deref() == Some(lc));
        if !is_local_file {
            continue;
        }
        let Some(id) = entry
            .key
            .strip_prefix("aigit-agent.host.")
            .and_then(|rest| rest.strip_suffix(".path"))
        else {
            continue;
        };
        let path = entry
            .value_utf8()
            .map(PathBuf::from)
            .ok_or_else(|| format!("请为 {} 登记 UTF-8 路径", entry.key));
        if let Some(old) = programs.get_mut(id) {
            *old = Err(format!("{} 重复登记，请只保留一个值", entry.key));
        } else {
            programs.insert(id.to_owned(), path);
        }
    }
    Registry::from_map(programs)
}

fn read_host_cache(data: &Path, slot_key: &str) -> Option<Registry> {
    let bytes = fs::read(cache_path(data)).ok()?;
    let cache: DiskCache = serde_json::from_slice(&bytes).ok()?;
    if cache.format != CACHE_FORMAT {
        return None;
    }
    let entry = cache.hosts.get(slot_key)?;
    if !stamp_matches(&entry.git_exe) || !entry.files.iter().all(stamp_matches) {
        return None;
    }
    Some(Registry::from_map(entry.programs.clone()))
}

/// Populate both `config` and `hosts` entries in `config-cache.json` under one
/// lock from a single `git config --includes --show-scope --show-origin --null --list` call.
pub(super) fn write_warmed_caches(
    data: &Path,
    dirs: &RepoDirs,
    entries: &[ConfigOriginEntry],
    config_entry: Option<(String, &Config)>,
    precomputed_hosts: Option<&Registry>,
) {
    let Some(git_exe_path) = resolve_git_exe() else {
        return;
    };
    let git_exe = stat_stamp(&git_exe_path);
    if !git_exe.exists {
        return;
    }
    let cfg_record = config_entry.map(|(slot, cfg)| {
        let files = collect_watched_paths(dirs, entries)
            .into_iter()
            .map(|p| stat_stamp(&p))
            .collect();
        (
            slot,
            CacheEntry {
                git_exe: git_exe.clone(),
                files,
                config: StoredConfig::from(cfg),
            },
        )
    });
    let owned_hosts;
    let hosts = match precomputed_hosts {
        Some(reg) => reg,
        None => {
            owned_hosts = local_hosts_from_entries(dirs, entries);
            &owned_hosts
        }
    };
    let host_record = (
        host_slot_key(dirs),
        HostRegistryCache {
            git_exe,
            files: host_watched_files(dirs),
            programs: hosts.to_map(),
        },
    );
    update_disk_cache(data, |cache| {
        if let Some((slot, entry)) = cfg_record {
            insert_bounded(&mut cache.entries, slot, entry);
        }
        insert_bounded(&mut cache.hosts, host_record.0, host_record.1);
    });
}

fn write_host_cache(data: &Path, slot_key: String, hosts: &Registry, dirs: &RepoDirs) {
    let Some(git_exe_path) = resolve_git_exe() else {
        return;
    };
    let git_exe = stat_stamp(&git_exe_path);
    if !git_exe.exists {
        return;
    }
    let entry = HostRegistryCache {
        git_exe,
        files: host_watched_files(dirs),
        programs: hosts.to_map(),
    };
    update_disk_cache(data, |cache| {
        insert_bounded(&mut cache.hosts, slot_key, entry);
    });
}

/// Read repo-local `aigit-agent.host.<id>.path` registrations using `config-cache.json`
/// so warm hooks run 0 `git config` subprocesses and cold cache misses warm BOTH
/// `hosts` and `aigit-agent.*` config in 1 single `git config` spawn.
pub(crate) fn read_local_hosts(cwd: &Path) -> Result<Registry, String> {
    let mut dirs = None;
    let data = disk_cache_dir(|| {
        dirs = kit_git::discover_dirs(cwd, false).ok();
        dirs.as_ref().map(RepoDirs::data_dir)
    });
    let Some(dirs) = dirs else {
        return Registry::read(kit_git::command(cwd)).map_err(|e| e.message);
    };
    let Some(data) = data else {
        return Registry::read(kit_git::command_for(&dirs)).map_err(|e| e.message);
    };
    let host_slot = host_slot_key(&dirs);
    if let Some(hit) = read_host_cache(&data, &host_slot) {
        return Ok(hit);
    }
    if let Ok(entries) = kit_git::config_list_with_origin_at(&dirs) {
        let registry = local_hosts_from_entries(&dirs, &entries);
        let parsed_cfg = Config::from_origin_entries(&entries).ok();
        let cfg_slot = parsed_cfg.as_ref().and_then(|(cfg, all_file_origins)| {
            all_file_origins.then(|| (cache_slot_key(&dirs), cfg))
        });
        write_warmed_caches(&data, &dirs, &entries, cfg_slot, Some(&registry));
        return Ok(registry);
    }
    let registry = Registry::read(kit_git::command_for(&dirs)).map_err(|e| e.message)?;
    write_host_cache(&data, host_slot, &registry, &dirs);
    Ok(registry)
}
