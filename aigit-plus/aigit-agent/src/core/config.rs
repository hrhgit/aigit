//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.

use super::premise::Wait;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    /// More verification commands, each a command-line prefix
    /// (`aigit-agent.check`, may be given several times or as multiple lines).
    pub checks: Vec<String>,
    /// How long the end of a turn waits for its landing
    /// (`aigit-agent.turnEndWait`, seconds, default 20).
    pub turn_end_wait: Duration,
    /// Steps in a row without touching the files written since the last
    /// landing before landing anyway (`aigit-agent.idleSteps`, default 10).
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
}

impl Default for Config {
    fn default() -> Config {
        Config {
            checks: Vec::new(),
            turn_end_wait: Duration::from_secs(20),
            idle_steps: 10,
            alarm_after: 1800,
            wait: Wait {
                confirm: 10,
                check: 1800,
            },
            wake: true,
            background_hold: 7200,
        }
    }
}

impl Config {
    /// Read with one `git config --null --get-regexp` run in `dir`.
    /// Logs genuine git config failures to stderr instead of silently swallowing them,
    /// falling back to defaults so hooks stay fail-open.
    pub fn load(dir: &Path) -> Config {
        match Self::try_load(dir) {
            Ok(config) => config,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                Config::default()
            }
        }
    }

    /// Read with one `git config --null --get-regexp` run in `dir`.
    /// Missing keys (exit code 1) yield defaults; genuine git/config errors return `Err`.
    pub fn try_load(dir: &Path) -> Result<Config, String> {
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
                    c.background_hold = secs.unwrap_or(c.background_hold);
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
    }
}
