//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.
//!
//! Reads go through one `git config --includes --show-origin --null --list` call
//! via `aigit_plugin_kit::git`, cached on disk in `<data>/agent/config-cache.json`
//! keyed by the `(path, exists, size, mtime, inode)` stamps of every origin /
//! candidate / included config file plus the resolved `git` executable itself.
//! On the hook hot path, a cache hit only `stat`s those files (0 `git` processes).

use super::config_cache::{cache_slot_key, disk_cache_dir, read_disk_cache, write_warmed_caches};
use super::delivery::premise::Wait;
use super::place::Place;
use super::test_queue::TestQueue;
use aigit_plugin_kit::git::{self as kit_git, ConfigOriginEntry, RepoDirs};
use aigit_plugin_kit::settings::{Kind, Scope, Setting};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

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
    /// Registered request-start extensions and their protocol versions.
    pub turn_start: std::collections::BTreeMap<String, String>,
    /// Registered before/after-write extensions and their protocol versions.
    pub on_write: std::collections::BTreeMap<String, String>,
    /// Registered extensions explaining landed commits, and their protocol versions.
    pub origin: std::collections::BTreeMap<String, String>,
    /// More verification commands, each a command-line prefix
    /// (`aigit-agent.check`, may be given several times or as multiple lines).
    pub checks: Vec<String>,
    pub(super) test_queue: TestQueue,
    /// How long the end of a turn waits for its landing
    /// (`aigit-agent.turnEndWait`, integer seconds, default 4, max 600).
    pub turn_end_wait: Duration,
    /// Steps in a row without touching the files written since the last
    /// landing before landing anyway (`aigit-agent.idleSteps`, positive integer, default 10).
    pub idle_steps: u32,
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
            turn_start: Default::default(),
            on_write: Default::default(),
            origin: Default::default(),
            checks: Vec::new(),
            test_queue: TestQueue::default(),
            turn_end_wait: Duration::from_secs(4),
            idle_steps: 10,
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

/// 供 `aigit settings` 列出，默认值和 [`Config::default`] 一致。
pub fn settings() -> Vec<Setting> {
    let of = |scope, kind, key: &str, title: &str| {
        Setting::new(scope, kind, &format!("aigit-agent.{key}"), "agent", title)
    };
    let c = Config::default();
    let machine = |key, value: u64, title| {
        of(Scope::Machine, Kind::Number, key, title).default(&value.to_string())
    };
    vec![
        Setting::enabled("agent", true, "按时机记版本、送话、落地和叫醒"),
        of(
            Scope::Repo,
            Kind::Switch,
            "testQueue",
            "把宿主中直接运行的常见测试和编译命令交给本机测试队列",
        )
        .default("true"),
        of(
            Scope::Repo,
            Kind::Switch,
            "wake",
            "有事要办时叫醒空闲的 agent",
        )
        .default("true"),
        of(
            Scope::Repo,
            Kind::List,
            "check",
            "哪些命令也算检查，写命令的开头",
        ),
        machine(
            "turnEndWait",
            c.turn_end_wait.as_secs(),
            "一轮结束时等落地多少秒",
        ),
        machine(
            "idleSteps",
            c.idle_steps.into(),
            "连续几步没碰改过的文件就落地",
        )
        .min(1),
        machine("alarmAfter", c.alarm_after, "话多久没送到算警报，秒"),
        machine("confirmWait", c.wait.confirm, "等重新确认一句话多少秒"),
        machine("checkWait", c.wait.check, "等重新核对一句话多少秒"),
        machine(
            "backgroundHold",
            c.background_hold,
            "后台命令在跑时最多等多少秒",
        ),
        machine(
            "foregroundHold",
            c.foreground_hold,
            "前台命令在跑时最多等多少秒",
        ),
    ]
}

impl Config {
    /// Read settings for a resolved [`Place`], cached in-process and on disk in
    /// `.git/aigit/agent/config-cache.json`.
    pub fn load_for(place: &Place) -> &'static Config {
        cache_or_load(place.gitdir.clone(), || {
            match Self::try_load_dirs(&place.repo_dirs()) {
                Ok(config) => config,
                Err(e) => {
                    aigit_plugin_kit::warn!("aigit-agent: {e}");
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
                    aigit_plugin_kit::warn!("aigit-agent: {e}");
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
        let slot = disk_cache_dir(|| Some(dirs.data_dir())).map(|dir| (dir, cache_slot_key(dirs)));
        if let Some((data_dir, slot_key)) = &slot
            && let Some(hit) = read_disk_cache(data_dir, slot_key)
        {
            return Ok(hit);
        }

        let entries = kit_git::config_list_with_origin_at(dirs).map_err(|e| e.message)?;
        let (config, all_file_origins) = Self::from_origin_entries(&entries)?;

        if let Some((data_dir, slot_key)) = slot {
            write_warmed_caches(
                &data_dir,
                dirs,
                &entries,
                all_file_origins.then_some((slot_key, &config)),
                None,
            );
        }
        Ok(config)
    }

    pub(super) fn from_origin_entries(
        entries: &[ConfigOriginEntry],
    ) -> Result<(Config, bool), String> {
        let mut pairs = Vec::new();
        let mut all_file_origins = true;
        for entry in entries {
            if entry.file_path().is_none() {
                all_file_origins = false;
            }
            if entry.key.starts_with("aigit-agent.") || TestQueue::uses_key(&entry.key) {
                pairs.push((entry.key.clone(), Some(entry.value.clone())));
            }
        }
        // 空值表示同一个键前面写的都不算，仓库设置靠它盖过本机写的多条。
        let kept = kit_git::drop_cleared(pairs);
        let test_queue = TestQueue::from_pairs(&kept);
        let pairs = kept
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect();
        let mut config = Self::from_pairs(pairs)?;
        config.test_queue = test_queue;
        Ok((config, all_file_origins))
    }

    fn from_pairs(pairs: Vec<(String, String)>) -> Result<Config, String> {
        let mut c = Config::default();
        let mut turn_end_wait_raw: Option<String> = None;
        for (key, raw_value) in pairs {
            let value = raw_value.trim();
            let secs = value.parse::<u64>().ok();
            match key.to_ascii_lowercase().as_str() {
                key if key.starts_with("aigit-agent.turnstart.") => {
                    c.turn_start
                        .insert(key["aigit-agent.turnstart.".len()..].into(), value.into());
                }
                key if key.starts_with("aigit-agent.onwrite.") => {
                    c.on_write
                        .insert(key["aigit-agent.onwrite.".len()..].into(), value.into());
                }
                key if key.starts_with("aigit-agent.origin.") => {
                    c.origin
                        .insert(key["aigit-agent.origin.".len()..].into(), value.into());
                }
                "aigit-agent.check" => {
                    for line in raw_value.lines().map(str::trim).filter(|l| !l.is_empty()) {
                        c.checks.push(line.into());
                    }
                }
                "aigit-agent.turnendwait" => {
                    turn_end_wait_raw = Some(value.to_string());
                }
                "aigit-agent.idlesteps" => {
                    let n = value.parse::<u32>().ok().filter(|&n| n > 0);
                    c.idle_steps = n.unwrap_or(c.idle_steps);
                }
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

pub(super) fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

pub(super) fn has_ephemeral_config_env() -> bool {
    ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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
            &["config", "aigit-agent.idleSteps", "4"][..],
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
        assert_eq!(loaded.idle_steps, 4);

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

        fs::write(tmp.0.join(".git/config"), "[core\nbroken =").unwrap();
        assert!(Config::try_load(&tmp.0).is_err());
    }
}
