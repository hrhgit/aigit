//! Commands that wait in one process for the center to change: `aigit events --wait`
//! and the single queue-entry wait loop (`entry`, shared by `land`, `revert`,
//! and `queue wait`).
use crate::center::Center;
use crate::workdir::{self, RUNNER_LOCK, ask, cli_entry, not_landed, rejection};
use aigit_core::error::Result;
use aigit_core::platform;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// What `aigit events` reads.
pub struct EventsAsk {
    pub since: i64,
    pub change: Option<String>,
    pub limit: i64,
    /// Seconds to wait for one, when there is none yet.
    pub wait: Option<u64>,
    /// Only these kinds (all when empty).
    pub kinds: Vec<String>,
    /// Not these kinds.
    pub exclude: Vec<String>,
}

/// `aigit events`: the events after `since` (of the kinds asked), waiting
/// up to `wait` seconds for one when there is none yet.
pub fn events(center: &Center, ask_for: &EventsAsk) -> Result<Value> {
    let wait = ask_for.wait.unwrap_or(0);
    if wait > 0 {
        center.git.rest();
    }
    let until = Instant::now() + Duration::from_secs(wait);
    let mut since = ask_for.since;
    loop {
        let req = json!({
            "op": "events", "since": since, "change": ask_for.change,
            "limit": ask_for.limit, "kinds": ask_for.kinds, "exclude": ask_for.exclude,
        });
        let r = ask(center, req)?;
        let found = r["events"].as_array().is_some_and(|e| !e.is_empty());
        if found || Instant::now() >= until {
            return Ok(r);
        }
        since = r["next"].as_i64().unwrap_or(since).max(since);
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Options for waiting on one queue entry (`entry`).
#[derive(Clone, Copy, Default)]
pub struct WaitOpts {
    /// Seconds to wait at most (`None`: wait until settled).
    pub timeout: Option<u64>,
    /// Keep waiting on any `waiting` state until terminal (`queue wait --settled`).
    pub settled: bool,
    /// Keep waiting on `waiting` when `detail.auto == true` (`queue wait`).
    /// `land` and `revert` leave this false so they return immediately with exit 0.
    pub wait_auto: bool,
}

/// Outcome of `wait::entry`.
pub enum WaitOutcome {
    Done(Value),
    TimedOut(Value),
}

/// Single waiting loop for `land`, `revert`, and `queue wait`: fails fast via
/// `platform::check_not_held` if the caller already holds `runner.lock`, kicks the
/// runner before entering the loop and every 2 seconds while waiting, and stops
/// once the entry leaves `queued` (and, when `settled` or `wait_auto`, leaves
/// the relevant `waiting` state).
pub fn entry(center: &Center, id: i64, opts: WaitOpts) -> Result<WaitOutcome> {
    platform::check_not_held(&center.lock_path(RUNNER_LOCK))?;
    workdir::kick_runner(center, None);
    center.git.rest();
    let until = opts
        .timeout
        .map(|secs| Instant::now() + Duration::from_secs(secs));
    let start = Instant::now();
    let mut kicked = Instant::now();
    loop {
        let resp = ask(center, json!({"op": "queue", "entry": id}))?;
        let found = cli_entry(&resp["entries"][0]);
        let state = found["state"].as_str().unwrap_or("");
        let keep_waiting = state == "queued"
            || (state == "waiting"
                && (opts.settled || (opts.wait_auto && found["detail"]["auto"] == true)));
        if !keep_waiting {
            return Ok(WaitOutcome::Done(found));
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            return Ok(WaitOutcome::TimedOut(found));
        }
        if kicked.elapsed() > Duration::from_secs(2) {
            workdir::kick_runner(center, None);
            kicked = Instant::now();
        }
        let pause = if start.elapsed() < Duration::from_secs(2) {
            10
        } else {
            100
        };
        std::thread::sleep(Duration::from_millis(pause));
    }
}

/// `aigit queue wait <entry>`: wait until request `entry` leaves the line.
pub fn queue_wait(
    center: &Center,
    id: i64,
    timeout: Option<u64>,
    settled: bool,
) -> Result<(Value, i32)> {
    let found = match entry(
        center,
        id,
        WaitOpts {
            timeout,
            settled,
            wait_auto: true,
        },
    )? {
        WaitOutcome::Done(found) => found,
        WaitOutcome::TimedOut(found) => {
            return Ok((json!({"entry": found, "timed_out": true}), 3));
        }
    };
    match found["state"].as_str().unwrap_or("") {
        "landed" | "noop" => Ok((json!({"entry": found, "timed_out": false}), 0)),
        _ => {
            let why = rejection(&found);
            let (mut value, code) = not_landed(found, "请求", why)?;
            value["timed_out"] = json!(false);
            Ok((value, code))
        }
    }
}
