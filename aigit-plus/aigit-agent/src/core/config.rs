//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.
//!
//! Reads go through one `git config --includes --show-origin --null --list` call
//! via `aigit_plugin_kit::git`, cached on disk in `<data>/agent/config-cache.json`
//! keyed by the `(path, exists, size, mtime, inode)` stamps of every origin /
//! candidate / included config file plus the resolved `git` executable itself.
//! On the hook hot path, a cache hit only `stat`s those files (0 `git` processes).

use super::place::Place;
use super::premise::Wait;
use super::state;
use crate::platform;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{self as kit_git, ConfigOriginEntry, RepoDirs};
use aigit_plugin_kit::platform as kit_platform;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

/// Per-process cache keyed by git directory so each process reads git config
/// at most once per repository instead of repeating lazy loads across modules.
fn process_cache() -> &'static Mutex<HashMap<PathBuf, &'static Config>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, &'static Config>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_or_load(key: PathBuf, load: impl FnOnce() -> Config) -> &'static Config {
    if let Ok(guard) = process_cache().lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached;
    }
    let loaded = Box::leak(Box::new(load()));
    if let Ok(mut guard) = process_cache().lock() {
        return guard.entry(key).or_insert(loaded);
    }
    loaded
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// More verification commands, each a command-line prefix
    /// (`aigit-agent.check`, may be given several times or as multiple lines).
    pub checks: Vec<String>,
    /// How long the end of a turn waits for its landing
    /// (`aigit-agent.turnEndWait`, integer seconds, default 20, max 600).
    pub turn_end_wait: Duration,
    /// How long something may wait to be said before it is an alarm
    /// (`aigit-agent.alarmAfter`, seconds, default 1800).
    pub alarm_after: u64,
    /// How long words told for an older version wait for their teller to
    /// say them again for the newest one (`aigit-agent.confirmWait`,
    /// seconds, default 10), and how long they wait while their teller says
    /// it is checking them again (`aigit-agent.checkWait`, seconds, default
    /// 1800).
    pub wait: Wait,
    /// Whether to wake an idle session from outside when todos arrive
    /// (`aigit-agent.wake`, default true).
    pub wake: bool,
    /// How long, at most, a command left running in the background keeps
    /// main out of the directory (`aigit-agent.backgroundHold`, seconds,
    /// default 7200).
    pub background_hold: u64,
    /// How long, at most, a foreground shell/multi-file tool keeps main out
    /// of the directory via kernel `aigit hold` (`aigit-agent.foregroundHold`,
    /// seconds, default 600; `0` disables foreground tool holds).
    pub foreground_hold: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            checks: Vec::new(),
            turn_end_wait: Duration::from_secs(20),
            alarm_after: 1800,
            wait: Wait {
                confirm: 10,
                check: 1800,
            },
            wake: true,
            background_hold: 7200,
            foreground_hold: 600,
        }
    }
}

impl Config {
    /// Read settings for a resolved [`Place`], cached in-process and on disk in
    /// `.git/aigit/agent/config-cache.json`.
    pub fn load_for(place: &Place) -> &'static Config {
        cache_or_load(place.gitdir.clone(), || {
            match Self::try_load_dirs(&place.repo_dirs()) {
                Ok(config) => config,
                Err(e) => {
                    eprintln!("aigit-agent: {e}");
                    Config::default()
                }
            }
        })
    }

    /// Read settings for `dir`, cached once per repository per process and on disk.
    /// Logs genuine git/config errors to stderr instead of silently swallowing them,
    /// falling back to defaults so hooks stay fail-open.
    pub fn load(dir: &Path) -> &'static Config {
        let dirs = kit_git::discover_dirs(dir, true).ok();
        let key = dirs
            .as_ref()
            .map(|d| d.git_dir.clone())
            .unwrap_or_else(|| dir.to_path_buf());
        cache_or_load(key, || {
            let res = match &dirs {
                Some(d) => Self::try_load_dirs(d),
                None => Self::try_load_fallback(dir),
            };
            match res {
                Ok(config) => config,
                Err(e) => {
                    eprintln!("aigit-agent: {e}");
                    Config::default()
                }
            }
        })
    }

    /// Parse settings directly, returning `Err` on git config syntax errors or
    /// invalid `turnEndWait` (such as fractional seconds).
    #[cfg(test)]
    pub fn try_load(dir: &Path) -> Result<Config, String> {
        match kit_git::discover_dirs(dir, true) {
            Ok(dirs) => Self::try_load_dirs(&dirs),
            Err(_) => Self::try_load_fallback(dir),
        }
    }

    fn try_load_fallback(dir: &Path) -> Result<Config, String> {
        let pairs = kit_git::config_regexp_in(dir, r"^aigit-agent\.").map_err(|e| e.message)?;
        Self::from_pairs(pairs)
    }

    fn try_load_dirs(dirs: &RepoDirs) -> Result<Config, String> {
        let cacheable_env = !has_ephemeral_config_env();
        let data_dir = dirs.data_dir();
        let can_disk_cache = cacheable_env && data_dir.is_dir();
        let slot = can_disk_cache.then(|| cache_slot_key(dirs));
        if let Some(slot_key) = slot.as_deref()
            && let Some(hit) = read_disk_cache(&data_dir, slot_key)
        {
            return Ok(hit);
        }

        let entries = kit_git::config_list_with_origin_at(dirs).map_err(|e| e.message)?;
        let mut pairs = Vec::new();
        let mut all_file_origins = true;
        for entry in &entries {
            if entry.file_path().is_none() {
                all_file_origins = false;
            }
            if entry.key.starts_with("aigit-agent.") {
                pairs.push((entry.key.clone(), entry.value.clone()));
            }
        }
        let config = Self::from_pairs(pairs)?;

        if let Some(slot_key) = slot
            && all_file_origins
            && let Some(entry) = build_cache_entry(dirs, &entries, &config)
        {
            write_disk_cache(&data_dir, slot_key, entry);
        }
        Ok(config)
    }

    fn from_pairs(pairs: Vec<(String, String)>) -> Result<Config, String> {
        let mut c = Config::default();
        let mut turn_end_wait_raw: Option<String> = None;
        for (key, raw_value) in pairs {
            let value = raw_value.trim();
            let secs = value.parse::<u64>().ok();
            match key.to_ascii_lowercase().as_str() {
                "aigit-agent.check" => {
                    for line in raw_value.lines().map(str::trim).filter(|l| !l.is_empty()) {
                        c.checks.push(line.into());
                    }
                }
                "aigit-agent.turnendwait" => {
                    turn_end_wait_raw = Some(value.to_string());
                }
                // Retired config key (`aigit-agent.idleSteps`): ignored without error.
                "aigit-agent.idlesteps" => {}
                "aigit-agent.alarmafter" => c.alarm_after = secs.unwrap_or(c.alarm_after),
                "aigit-agent.confirmwait" => {
                    c.wait.confirm = secs.map_or(c.wait.confirm, |n| n.min(600));
                }
                "aigit-agent.checkwait" => {
                    c.wait.check = secs.map_or(c.wait.check, |n| n.min(86400));
                }
                "aigit-agent.backgroundhold" => {
                    c.background_hold = secs.map_or(c.background_hold, |n| n.min(86400));
                }
                "aigit-agent.foregroundhold" => {
                    c.foreground_hold = secs.map_or(c.foreground_hold, |n| n.min(7200));
                }
                "aigit-agent.wake" => {
                    c.wake = parse_bool(value).unwrap_or(c.wake);
                }
                _ => {}
            }
        }
        if let Some(raw) = turn_end_wait_raw {
            let n = raw.parse::<u64>().map_err(|_| {
                format!("配置 aigit-agent.turnEndWait 只接受非负整数秒，收到：{raw:?}")
            })?;
            c.turn_end_wait = Duration::from_secs(n.min(600));
        }
        Ok(c)
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn has_ephemeral_config_env() -> bool {
    ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

const CACHE_FORMAT: u32 = 1;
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
struct CacheEntry {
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

fn cache_slot_key(dirs: &RepoDirs) -> String {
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

    // 1. Every file path reported by `git config --show-origin`.
    for entry in entries {
        if let Some(p) = entry.file_path() {
            let abs = if p.is_absolute() { p } else { base_cwd.join(p) };
            if abs != Path::new("/dev/null") {
                set.insert(abs.clone());
            }
            // 2. Include targets (even if missing/empty today) so creating them invalidates cache.
            let is_include = entry.key == "include.path"
                || (entry.key.starts_with("includeif.") && entry.key.ends_with(".path"));
            if is_include && let Some(target) = resolve_include_target(&abs, entry.value.trim()) {
                set.insert(target);
            }
        }
    }

    // 3. Standard candidate git config files (so adding a new file invalidates cache).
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

fn build_cache_entry(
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

fn read_disk_cache(data: &Path, slot_key: &str) -> Option<Config> {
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

fn write_disk_cache(data: &Path, slot_key: String, entry: CacheEntry) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "aigit-agent-config-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn multiline_check_and_bad_config_and_decimal_turn_end_wait() {
        let tmp = TempDir::new("multiline");
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        for args in [
            &["config", "aigit-agent.check", "just test\n\n  ./run-ci  "][..],
            &["config", "--add", "aigit-agent.check", "make verify"][..],
            &["config", "aigit-agent.turnEndWait", "15"][..],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&tmp.0)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }

        let loaded = Config::try_load(&tmp.0).expect("valid config");
        assert_eq!(loaded.checks, vec!["just test", "./run-ci", "make verify"]);
        assert_eq!(loaded.turn_end_wait, Duration::from_secs(15));

        // Fractional seconds in `turnEndWait` must fail explicitly.
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["config", "aigit-agent.turnEndWait", "0.2"])
                .status()
                .unwrap()
                .success()
        );
        let err = Config::try_load(&tmp.0).unwrap_err();
        assert!(err.contains("turnEndWait"), "{err}");

        // Corrupt .git/config must return Err rather than silently falling back.
        fs::write(tmp.0.join(".git/config"), "[aigit-agent\nbroken =").unwrap();
        assert!(Config::try_load(&tmp.0).is_err());
        fs::write(tmp.0.join(".git/config"), "[core\nbroken =").unwrap();
        assert!(Config::try_load(&tmp.0).is_err());
    }

    #[test]
    fn disk_cache_hits_and_invalidates_on_edit_and_include_and_ignores_orphan_worktree() {
        let tmp = TempDir::new("cache");
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        // Simulate an aigit data dir so disk cache is active.
        fs::create_dir_all(tmp.0.join(".git/aigit")).unwrap();

        // Orphan config.worktree without extensions.worktreeConfig must be ignored by git.
        fs::write(
            tmp.0.join(".git/config.worktree"),
            "[aigit-agent]\n\talarmAfter = 0\n",
        )
        .unwrap();
        let loaded = Config::try_load(&tmp.0).expect("default config");
        assert_eq!(loaded.alarm_after, 1800);
        assert!(tmp.0.join(".git/aigit/agent/config-cache.json").is_file());

        // Included file change invalidates cache.
        let extra = tmp.0.join("extra.gitconfig");
        fs::write(&extra, "[aigit-agent]\n\talarmAfter = 77\n").unwrap();
        let cfg_path = tmp.0.join(".git/config");
        let base = fs::read_to_string(&cfg_path).unwrap();
        fs::write(
            &cfg_path,
            format!("{base}\n[include]\n\tpath = {}\n", extra.display()),
        )
        .unwrap();
        assert_eq!(Config::try_load(&tmp.0).unwrap().alarm_after, 77);

        fs::write(&extra, "[aigit-agent]\n\talarmAfter = 99\n").unwrap();
        assert_eq!(Config::try_load(&tmp.0).unwrap().alarm_after, 99);
    }
}
