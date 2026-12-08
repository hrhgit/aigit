//! Commands that wait in one process for the center to change, so a plugin
//! that waits starts one program instead of polling with many: `aigit
//! events --wait` (new events) and `aigit queue wait` (a request leaving the
//! line). Both only read; they ask SQLite, not git, while they wait.
use crate::workdir::{self, ask, not_landed, rejection};
use aigit_core::Store;
use aigit_core::error::Result;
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

/// The states of a request still in line: the queue has not finished it.
fn in_line(state: &str) -> bool {
    matches!(state, "queued" | "asking" | "landing")
}

/// `aigit queue wait <entry>`: wait until request `entry` leaves the line,
/// as `aigit land` does after it asks (the same answers and exit codes: 0
/// landed or already on main, 2 a hook said to wait, an error `rejected` or
/// `canceled`). With `settled`, a request told to wait is waited for too,
/// until it lands, is turned down or canceled. `timeout` seconds at most:
/// still in line then, exit code 3 and `timed_out`. Meanwhile, a queue
/// nobody works on is started every two seconds (`kick_runner`), and a
/// request told to wait that is due is asked again.
pub fn queue_wait(
    store: &Store,
    entry: i64,
    timeout: Option<u64>,
    settled: bool,
) -> Result<(Value, i32)> {
    let until = timeout.map(|secs| Instant::now() + Duration::from_secs(secs));
    let start = Instant::now();
    let mut kicked = Instant::now();
    store.git.rest(); // the wait may be long, and asks git nothing
    let found = loop {
        let found = ask(store, json!({"op": "entry", "entry": entry}))?;
        let state = found["state"].as_str().unwrap_or("");
        if !in_line(state) && !(settled && state == "waiting") {
            break found;
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            return Ok((json!({"entry": found, "timed_out": true}), 3));
        }
        if kicked.elapsed() > Duration::from_secs(2) {
            workdir::kick_runner(&store.git.common, Some(store), false);
            kicked = Instant::now();
        }
        let pause = if start.elapsed() < Duration::from_secs(2) {
            10
        } else {
            100
        };
        std::thread::sleep(Duration::from_millis(pause));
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
