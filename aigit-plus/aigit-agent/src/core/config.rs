//! The plugin's settings, in git's configuration under `aigit-agent.*`.
//! Every one has a default; nothing has to be set.

use super::premise::Wait;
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
    /// How long words told for an older version wait for their teller to
    /// say them again for the newest one (`aigit-agent.confirmWait`,
    /// seconds, default 10), and how long they wait while their teller says
    /// it is checking them again (`aigit-agent.checkWait`, seconds, default
    /// 1800).
    pub wait: Wait,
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
        }
    }
}

impl Config {
    /// Read with one `git config` run in `dir`. A value that does not read
    /// leaves the setting as it was.
    pub fn load(dir: &Path) -> Config {
        let mut c = Config::default();
        let out = git(dir, &["config", "--get-regexp", r"^aigit-agent\."]).unwrap_or_default();
        for line in out.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let value = value.trim();
            let secs = value.parse::<u64>().ok();
            match key.to_ascii_lowercase().as_str() {
                "aigit-agent.check" if !value.is_empty() => c.checks.push(value.into()),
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
                _ => {}
            }
        }
        c
    }
}
