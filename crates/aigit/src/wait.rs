//! Commands that wait in one process for the center to change, so a plugin
//! that waits starts one program instead of polling with many: `aigit
//! events --wait` (new events) and the single queue-entry wait loop (`entry`,
//! shared by `land`, `revert`, and `queue wait`). Both only read; they ask
//! SQLite, not git, while they wait.
use crate::workdir::{self, ask, not_landed, rejection};
use aigit_core::error::{Result, err};
use aigit_core::{Store, queue};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Refuse waiting commands invoked inside a `pre-land` hook: the queue runner
/// holds its lock waiting for the hook, so waiting for the queue would
/// deadlock until `aigit.hookTimeout`.
pub fn guard_in_hook(name: &str, no_wait: bool) -> Result<()> {
    if !no_wait && std::env::var_os(queue::IN_HOOK).is_some() {
        let hint = match name {
            "queue wait" => {
                "不要在 pre-land hook 里运行 aigit queue wait；放到后台、hook 结束后才运行的程序，去掉环境变量 "
            }
            _ => {
                "在 hook 里用 --no-wait：请求排在后面，hook 结束之后处理。放到后台、hook 结束后才运行的程序，去掉环境变量 "
            }
        };
        let text = format!(
            "这条 aigit {name} 是从 pre-land hook 里运行的。它要等队列处理它的请求，而处理队列的程序正在等这个 hook 跑完，等不到。{hint}{}",
            queue::IN_HOOK
        );
        return err("nested", text);
    }
    Ok(())
}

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
pub fn events(store: &Store, ask_for: &EventsAsk) -> Result<Value> {
    let wait = ask_for.wait.unwrap_or(0);
    if wait > 0 {
        // Waiting asks SQLite only; release open git pack handles while sleeping.
        store.git.rest();
    }
    let until = Instant::now() + Duration::from_secs(wait);
    let mut since = ask_for.since;
    loop {
        let req = json!({
            "op": "events", "since": since, "change": ask_for.change,
            "limit": ask_for.limit, "kinds": ask_for.kinds, "exclude": ask_for.exclude,
        });
        let mut r = ask(store, req)?;
        let found = r["events"].as_array().is_some_and(|e| !e.is_empty());
        if found || Instant::now() >= until {
            return Ok(r);
        }
        // Events of other kinds went by: read on from after them, and say
        // so in `next` if nothing comes.
        since = r["next"].as_i64().unwrap_or(since).max(since);
        r["next"] = json!(since);
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Options for waiting on one queue entry (`entry`).
#[derive(Clone, Copy)]
pub struct WaitOpts {
    /// Seconds to wait at most (`None`: wait until settled).
    pub timeout: Option<u64>,
    /// Keep waiting on any `waiting` state until terminal (`queue wait --settled`).
    pub settled: bool,
    /// Keep waiting on `waiting` when `detail.auto == true` (`queue wait`).
    /// `land` and `revert` leave this false so they return immediately with exit 0.
    pub wait_auto: bool,
    /// Command name used in `guard_in_hook` error messages.
    pub command: &'static str,
}

impl Default for WaitOpts {
    fn default() -> Self {
        Self {
            timeout: None,
            settled: false,
            wait_auto: false,
            command: "queue wait",
        }
    }
}

/// Outcome of `wait::entry`.
pub enum WaitOutcome {
    Done(Value),
    TimedOut(Value),
}

/// Single waiting loop for `land`, `revert`, and `queue wait`: guards against
/// running inside a `pre-land` hook, kicks the runner (with `overdue` checks)
/// before entering the loop and every 2 seconds while waiting, and stops once
/// the entry leaves `queue::WORKED_ON` (and, when `settled` or `wait_auto`,
/// leaves the relevant `waiting` state).
pub fn entry(store: &Store, id: i64, opts: WaitOpts) -> Result<WaitOutcome> {
    guard_in_hook(opts.command, false)?;
    workdir::kick_runner(store, false);
    store.git.rest(); // the wait may be long, and asks git nothing
    let until = opts
        .timeout
        .map(|secs| Instant::now() + Duration::from_secs(secs));
    let start = Instant::now();
    let mut kicked = Instant::now();
    loop {
        let found = ask(store, json!({"op": "entry", "entry": id}))?;
        let state = found["state"].as_str().unwrap_or("");
        let keep_waiting = queue::WORKED_ON.contains(&state)
            || (state == "waiting"
                && (opts.settled || (opts.wait_auto && found["detail"]["auto"] == true)));
        if !keep_waiting {
            return Ok(WaitOutcome::Done(found));
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            return Ok(WaitOutcome::TimedOut(found));
        }
        if kicked.elapsed() > Duration::from_secs(2) {
            workdir::kick_runner(store, false);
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
/// Keeps waiting on `waiting` when `detail.auto == true` (or `--settled`),
/// returning exit code 0 on `landed`/`noop`, 2 on manual `waiting`, 3 on
/// `--timeout`, and an error (`rejected`/`canceled`) with exit code 1.
pub fn queue_wait(
    store: &Store,
    id: i64,
    timeout: Option<u64>,
    settled: bool,
) -> Result<(Value, i32)> {
    let found = match entry(
        store,
        id,
        WaitOpts {
            timeout,
            settled,
            wait_auto: true,
            command: "queue wait",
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
