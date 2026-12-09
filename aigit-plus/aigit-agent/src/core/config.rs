//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.

use super::place::Place;
use super::premise::Wait;
use crate::platform;
use std::collections::HashMap;
use std::fs;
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

#[derive(Clone, Debug)]
pub struct Config {
    /// More verification commands, each a command-line prefix
    /// (`aigit-agent.check`, may be given several times or as multiple lines).
    pub checks: Vec<String>,
    /// How long the end of a turn waits for its landing
    /// (`aigit-agent.turnEndWait`, seconds, default 20).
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
    /// Read settings for a resolved [`Place`], cached once per repository per
    /// process and avoiding `git config` when no config file mentions
    /// `aigit-agent` or `include`.
    pub fn load_for(place: &Place) -> &'static Config {
        cache_or_load(place.gitdir.clone(), || {
            match Self::try_load_with_dirs(&place.root, Some(&place.gitdir), Some(&place.common)) {
                Ok(config) => config,
                Err(e) => {
                    eprintln!("aigit-agent: {e}");
                    Config::default()
                }
            }
        })
    }

    /// Read with one `git config --null --get-regexp` run in `dir` (skipped via
    /// fast negative scan when unconfigured), cached once per repository per process.
    /// Logs genuine git config failures to stderr instead of silently swallowing them,
    /// falling back to defaults so hooks stay fail-open.
    pub fn load(dir: &Path) -> &'static Config {
        let resolved = resolve_git_dirs(dir);
        let key = resolved
            .as_ref()
            .map(|(g, _)| g.clone())
            .unwrap_or_else(|| dir.to_path_buf());
        cache_or_load(key, || {
            let res = match &resolved {
                Some((g, c)) => Self::try_load_with_dirs(dir, Some(g), Some(c)),
                None => Self::try_load_with_dirs(dir, None, None),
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

    /// Read with one `git config --null --get-regexp` run in `dir` (skipped via
    /// fast negative scan when unconfigured, M-21).
    /// Missing keys (exit code 1) yield defaults; genuine git/config errors return `Err`.
    #[cfg(test)]
    pub fn try_load(dir: &Path) -> Result<Config, String> {
        Self::try_load_with_dirs(dir, None, None)
    }

    fn try_load_with_dirs(
        dir: &Path,
        gitdir: Option<&Path>,
        common: Option<&Path>,
    ) -> Result<Config, String> {
        if let Some(config) = fast_load_config(dir, gitdir, common) {
            return Ok(config);
        }
        let pairs = aigit_plugin_kit::git::config_regexp_in(dir, r"^aigit-agent\.")
            .map_err(|e| e.message)?;
        Ok(Self::from_pairs(pairs))
    }

    fn from_pairs(pairs: Vec<(String, String)>) -> Config {
        let mut c = Config::default();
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
                    if let Ok(secs) = value.parse::<f64>()
                        && secs.is_finite()
                        && secs >= 0.0
                    {
                        c.turn_end_wait = Duration::from_secs_f64(secs.min(600.0));
                    }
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
        c
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Maximum config file size eligible for the zero-subprocess negative scan.
const MAX_FAST_CONFIG_BYTES: u64 = 128 * 1024;

/// Conservative zero-subprocess config reader: parses plain `[aigit-agent]`
/// `key = value` pairs across system/global/local/worktree files in exact git
/// precedence order, returning `None` (falling back to `git config`) on any
/// `include`/`includeIf`, env override, quotes/escapes/continuations,
/// subsection, or syntax anomaly (M-21).
fn fast_load_config(dir: &Path, gitdir: Option<&Path>, common: Option<&Path>) -> Option<Config> {
    for env_key in ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG"] {
        if std::env::var_os(env_key).is_some_and(|v| !v.is_empty()) {
            return None;
        }
    }
    let resolved;
    let (gitdir, common) = match (gitdir, common) {
        (Some(g), Some(c)) => (g, c),
        _ => {
            resolved = resolve_git_dirs(dir)?;
            (resolved.0.as_path(), resolved.1.as_path())
        }
    };
    let mut pairs = Vec::new();
    collect_system_config(&mut pairs)?;
    collect_global_configs(&mut pairs)?;
    collect_file_pairs(&common.join("config"), true, &mut pairs)?;
    let wt_cfg = gitdir.join("config.worktree");
    if wt_cfg.exists() {
        collect_file_pairs(&wt_cfg, true, &mut pairs)?;
    }
    Some(Config::from_pairs(pairs))
}

fn resolve_git_dirs(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return Some((dot_git.clone(), dot_git));
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let rel = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    if rel.is_empty() {
        return None;
    }
    let gitdir = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        dir.join(rel)
    };
    let commondir_file = gitdir.join("commondir");
    let common = if let Ok(raw) = fs::read_to_string(&commondir_file) {
        let c = raw.trim();
        if c.is_empty() {
            return None;
        }
        if Path::new(c).is_absolute() {
            PathBuf::from(c)
        } else {
            gitdir.join(c)
        }
    } else {
        gitdir.clone()
    };
    Some((gitdir, common))
}

fn collect_global_configs(pairs: &mut Vec<(String, String)>) -> Option<()> {
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if global.is_empty() {
            return Some(());
        }
        return collect_file_pairs(Path::new(&global), false, pairs);
    }
    let home = platform::home_dir()?;
    // Per `git-config(1)`, `$XDG_CONFIG_HOME/git/config` is read before `~/.gitconfig`.
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("git")
        .join("config");
    if xdg.exists() {
        collect_file_pairs(&xdg, true, pairs)?;
    }
    let dot = home.join(".gitconfig");
    if dot.exists() {
        collect_file_pairs(&dot, true, pairs)?;
    }
    Some(())
}

fn collect_system_config(pairs: &mut Vec<(String, String)>) -> Option<()> {
    if let Some(no_sys) = std::env::var_os("GIT_CONFIG_NOSYSTEM")
        && parse_bool(&no_sys.to_string_lossy()) == Some(true)
    {
        return Some(());
    }
    if let Some(sys) = std::env::var_os("GIT_CONFIG_SYSTEM") {
        if sys.is_empty() {
            return Some(());
        }
        return collect_file_pairs(Path::new(&sys), false, pairs);
    }
    if let Some(etc) = platform::system_git_config()
        && etc.exists()
    {
        collect_file_pairs(&etc, true, pairs)?;
    }
    Some(())
}

fn collect_file_pairs(
    path: &Path,
    must_exist: bool,
    pairs: &mut Vec<(String, String)>,
) -> Option<()> {
    if path == Path::new("/dev/null") {
        return Some(());
    }
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if !must_exist && e.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    if !meta.is_file() || meta.len() > MAX_FAST_CONFIG_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if contains_ascii_ci(&bytes, b"include") {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut in_section = false;
    let mut in_agent = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let (header, after) = rest.split_once(']')?;
            let after = after.trim();
            if !after.is_empty() && !after.starts_with('#') && !after.starts_with(';') {
                return None;
            }
            let header_trimmed = header.trim();
            if header_trimmed.is_empty() {
                return None;
            }
            in_section = true;
            if header_trimmed.eq_ignore_ascii_case("aigit-agent") {
                in_agent = true;
            } else if contains_ascii_ci(header_trimmed.as_bytes(), b"aigit-agent") {
                // Subsection like `[aigit-agent "sub"]`: delegate to git.
                return None;
            } else {
                in_agent = false;
            }
            continue;
        }
        if !in_section {
            return None;
        }
        if !in_agent {
            continue;
        }
        let (k, v) = line.split_once('=')?;
        let key = k.trim();
        let val = v.trim();
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || val.contains(['"', '\\', '#', ';'])
        {
            return None;
        }
        pairs.push((format!("aigit-agent.{key}"), val.to_string()));
    }
    Some(())
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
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
    fn multiline_check_preserves_every_line_and_bad_config_reports_error() {
        let tmp = TempDir::new("multiline");
        let status = Command::new("git")
            .current_dir(&tmp.0)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        let set = Command::new("git")
            .current_dir(&tmp.0)
            .args(["config", "aigit-agent.check", "just test\n\n  ./run-ci  "])
            .status()
            .unwrap();
        assert!(set.success());
        let add = Command::new("git")
            .current_dir(&tmp.0)
            .args(["config", "--add", "aigit-agent.check", "make verify"])
            .status()
            .unwrap();
        assert!(add.success());

        let loaded = Config::try_load(&tmp.0).expect("valid config");
        assert_eq!(loaded.checks, vec!["just test", "./run-ci", "make verify"]);

        // Corrupt .git/config must return Err rather than silently falling back.
        fs::write(tmp.0.join(".git/config"), "[aigit-agent\nbroken =").unwrap();
        assert!(Config::try_load(&tmp.0).is_err());
        fs::write(tmp.0.join(".git/config"), "[core\nbroken =").unwrap();
        assert!(Config::try_load(&tmp.0).is_err());
    }

    #[test]
    fn fast_load_handles_plain_keys_and_bails_on_include() {
        let tmp = TempDir::new("fast-load");
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        // Plain [aigit-agent] settings parse via fast path matching git config;
        // retired `idleSteps` is tolerated without error.
        let cfg_path = tmp.0.join(".git/config");
        let base = fs::read_to_string(&cfg_path).unwrap();
        fs::write(
            &cfg_path,
            format!(
                "{base}\n[aigit-agent]\n\tidleSteps = 4\n\talarmAfter = 42\n\twake = false\n\tcheck = ./verify\n"
            ),
        )
        .unwrap();
        let loaded = Config::try_load(&tmp.0).expect("plain config");
        assert_eq!(loaded.alarm_after, 42);
        assert!(!loaded.wake);
        assert_eq!(loaded.checks, vec!["./verify"]);

        // `[include]` falls back to `git config` and honors included keys.
        let extra = tmp.0.join("extra.gitconfig");
        fs::write(&extra, "[aigit-agent]\n\talarmAfter = 77\n").unwrap();
        fs::write(
            &cfg_path,
            format!("{base}\n[include]\n\tpath = {}\n", extra.display()),
        )
        .unwrap();
        let included = Config::try_load(&tmp.0).expect("included config");
        assert_eq!(included.alarm_after, 77);
    }
}
