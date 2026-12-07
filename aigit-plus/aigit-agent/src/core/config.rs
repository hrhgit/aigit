//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.

use super::run::git;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    /// More verification commands, each a command-line prefix
    /// (`aigit-agent.check`, may be given several times).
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
}

impl Default for Config {
    fn default() -> Config {
        Config {
            checks: Vec::new(),
            turn_end_wait: Duration::from_secs(20),
            idle_steps: 10,
            alarm_after: 1800,
        }
    }
}

impl Config {
    /// Read with one `git config` run in `dir`.
    pub fn load(dir: &Path) -> Config {
        let mut config = Config::default();
        let out = git(dir, &["config", "--get-regexp", r"^aigit-agent\."]).unwrap_or_default();
        for line in out.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let value = value.trim();
            match key.to_ascii_lowercase().as_str() {
                "aigit-agent.check" if !value.is_empty() => config.checks.push(value.into()),
                "aigit-agent.turnendwait" => {
                    if let Ok(secs) = value.parse::<f64>()
                        && secs.is_finite()
                        && secs >= 0.0
                    {
                        config.turn_end_wait = Duration::from_secs_f64(secs.min(600.0));
                    }
                }
                "aigit-agent.idlesteps" => {
                    if let Ok(n) = value.parse::<u32>()
                        && n > 0
                    {
                        config.idle_steps = n;
                    }
                }
                "aigit-agent.alarmafter" => {
                    if let Ok(n) = value.parse::<u64>() {
                        config.alarm_after = n;
                    }
                }
                _ => {}
            }
        }
        config
    }
}
