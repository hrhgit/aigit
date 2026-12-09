//! Plugins that are told what happened (`on-event`) and plugin registration
//! / dispatch (`manage.rs`).
//!
//! Not in the kernel: the kernel records events, and whoever wants them reads
//! them (`aigit events`). This is one such reader. Any command that leaves
//! events behind starts it, so a plugin needs no process of its own that
//! stays up: it hands the events not handed over yet to `hooks/on-event`
//! and to every plugin named in `aigit.onEvent` (filtered by optional
//! `aigit.<name>.events` subscriptions).
mod manage;

pub use manage::{Points, add, add_text, list, list_text, remove, remove_text, run_external};

use crate::workdir::{lock_at, try_take};
use aigit_core::error::{Result, err};
use aigit_core::store::{now, test_pause};
use aigit_core::{Store, events, hook, platform};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs::File;

pub const POINT: &str = "on-event";
pub const KEY: &str = "aigit.onEvent";
/// Up to which event a program has been told: `event_seen:<name>`.
const SEEN: &str = "event_seen";
/// The last failure of a program, until it is told again with success.
const FAILED: &str = "event_failed";
const LOCK: &str = "event.lock";
/// So many events at a time.
const BATCH: i64 = 1000;

fn seen(store: &Store, name: &str) -> Result<Option<i64>> {
    let text = store.meta(&format!("{SEEN}:{name}"))?;
    Ok(text.and_then(|text| text.parse().ok()))
}

fn failure(store: &Store, name: &str) -> Option<Value> {
    let text = store.meta(&format!("{FAILED}:{name}")).ok().flatten()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

/// Event kinds subscribed by plugin `name` (`aigit.<name>.events`).
/// Empty means all event kinds (including for `hooks/on-event`).
fn subscribed_events(store: &Store, name: &str) -> Result<Vec<String>> {
    if name.is_empty() || !hook::plain(name) {
        return Ok(Vec::new());
    }
    let mut kinds = Vec::new();
    for kind in store.git.config_all(&hook::events_key(name))? {
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    Ok(kinds)
}

/// How long a program that failed `tries` times in a row is left alone:
/// `step` seconds, twice as long each time, an hour at most (or `step`, if
/// that is more).
fn wait(step: i64, tries: i64) -> i64 {
    step.saturating_mul(1 << (tries.clamp(1, 16) - 1))
        .min(step.max(3600))
}

/// When a program that failed is tried again.
fn retry_at(store: &Store, failed: &Value) -> i64 {
    let step = store.config_secs("aigit.eventRetry", 60).as_secs() as i64;
    let wait = wait(step, failed["tries"].as_i64().unwrap_or(1));
    failed["time"].as_i64().unwrap_or(0).saturating_add(wait)
}

/// When a command starts (or repository config changes): whoever is named and
/// has not been seen before is told of what happens from here on, this
/// command's own events included. Returns the current `on-event` program names.
pub fn notice(store: &Store) -> Result<Vec<String>> {
    let names = hook::names(store, POINT, KEY)?;
    for name in &names {
        if seen(store, name)?.is_none() {
            // The newest event as it is in the write that notes it: one
            // written in between is not left out of what is sent.
            store.init_meta_to_last_event(&format!("{SEEN}:{name}"))?;
        }
    }
    Ok(names)
}

/// Is anyone in `names` owed matching events, and is it time to hand them over?
/// For plugins with `aigit.<name>.events` subscriptions, scans past unmatched
/// events once and advances `event_seen:<name>` via CAS so they are not rescanned.
fn events_due_for(store: &Store, names: &[String], skip: &BTreeSet<String>) -> Result<bool> {
    if names.is_empty() {
        return Ok(false);
    }
    let last = events::last_event(store)?;
    for name in names {
        let Some(at) = seen(store, name)? else {
            continue;
        };
        if at >= last || skip.contains(name) {
            continue;
        }
        if failure(store, name).is_some_and(|failed| now() < retry_at(store, &failed)) {
            continue;
        }
        let kinds = subscribed_events(store, name)?;
        if kinds.is_empty() {
            return Ok(true);
        }
        let refs: Vec<&str> = kinds.iter().map(String::as_str).collect();
        let (matched, scanned_to) = events::scan_kinds(store, at, 1, &refs)?;
        if !matched.is_empty() {
            return Ok(true);
        }
        if scanned_to > at {
            let key = format!("{SEEN}:{name}");
            let _ = store.cas_meta(&key, Some(&at.to_string()), &scanned_to.to_string())?;
        }
    }
    Ok(false)
}

/// Is anyone owed events, and is it time to hand them over? `skip`: names
/// not to count.
fn events_due(store: &Store, skip: &BTreeSet<String>) -> Result<bool> {
    let names = hook::names(store, POINT, KEY)?;
    events_due_for(store, &names, skip)
}

enum Told {
    /// So many events, and it has them all now.
    All(usize),
    /// So many events, and then it failed.
    Failed(usize),
    /// It failed not long ago, and is left alone for now.
    Later,
}

/// Fetch the next batch of events for `program` after `at`.
/// Returns `Ok(None)` when no matching events remain (after advancing
/// `event_seen:<name>` past any trailing unmatched events).
fn next_batch(
    store: &Store,
    name: &str,
    at: i64,
    kinds: &[String],
) -> Result<Option<(Vec<Value>, i64)>> {
    if kinds.is_empty() {
        let ask = events::Ask {
            since: at,
            limit: BATCH,
            ..Default::default()
        };
        let batch = events::events(store, &ask)?;
        let list = batch["events"].as_array().cloned().unwrap_or_default();
        let Some(last) = list.last().and_then(|e| e["seq"].as_i64()) else {
            return Ok(None);
        };
        return Ok(Some((list, last)));
    }
    let refs: Vec<&str> = kinds.iter().map(String::as_str).collect();
    let (list, scanned_to) = events::scan_kinds(store, at, BATCH, &refs)?;
    if list.is_empty() {
        if scanned_to > at {
            let key = format!("{SEEN}:{name}");
            let _ = store.cas_meta(&key, Some(&at.to_string()), &scanned_to.to_string())?;
        }
        return Ok(None);
    }
    Ok(Some((list, scanned_to)))
}

/// Hand one program what it is owed, a batch at a time. The place it has
/// got to moves only when it says it took a batch (it ends with success):
/// after a failure or a crash of ours it is handed the same events again.
fn tell(store: &Store, program: &hook::Program) -> Result<Told> {
    let name = &program.name;
    let Some(mut at) = seen(store, name)? else {
        return Ok(Told::All(0)); // named while this command ran: the next one notices it
    };
    let mut failed = failure(store, name);
    if failed.as_ref().is_some_and(|f| now() < retry_at(store, f)) {
        return Ok(Told::Later);
    }
    let kinds = subscribed_events(store, name)?;
    let places = hook::Places::of(store);
    let limit = store.config_secs("aigit.eventTimeout", 60);
    let part = Some(name.as_str()).filter(|n| !n.is_empty());
    let scratch = hook::scratch(&store.dir, &format!("event-{}", part.unwrap_or("hook")))?;
    let mut told = 0;
    loop {
        let Some((events, next_seen)) = next_batch(store, name, at, &kinds)? else {
            return Ok(Told::All(told));
        };
        let first = events.first().and_then(|e| e["seq"].as_i64());
        let last_delivered = events.last().and_then(|e| e["seq"].as_i64()).unwrap_or(at);
        store.durable_to(last_delivered)?;
        let input: String = events.iter().map(|event| format!("{event}\n")).collect();
        test_pause("tell");
        // It holds nothing of ours and may run any command of ours
        // (`hook::Called::OnEvent`).
        let why = match program.command(POINT, hook::Called::OnEvent, &places) {
            Err(why) => Some(why.message),
            Ok(mut cmd) => {
                cmd.current_dir(&store.git.common);
                store.git.rest(); // it may run for a while
                hook::run(cmd, &scratch, &input, limit, &|| Ok(false))?.failure(limit, 2000)
            }
        };
        let note = format!("{FAILED}:{name}");
        match why {
            None => {
                let seen_key = format!("{SEEN}:{name}");
                let next_text = next_seen.to_string();
                store.set_metas(&[(&seen_key, &next_text), (&note, "")])?;
                at = next_seen;
                told += events.len();
                failed = None; // a failure after this one is the first in a row
            }
            Some(why) => {
                let tries = failed.as_ref().and_then(|f| f["tries"].as_i64());
                let tries = tries.unwrap_or(0);
                let record = json!({"seq": first, "time": now(), "tries": tries + 1, "why": why});
                store.set_meta(&note, &record.to_string())?;
                return Ok(Told::Failed(told));
            }
        }
    }
}

/// Tell every program in `programs` what it is owed, all at once: one that
/// takes long (up to `aigit.eventTimeout`) holds up none of the others.
/// Each is told with a store of its own (a store is not shared between
/// threads); what each has been told is kept under its own name.
fn tell_all(store: &Store, programs: &[hook::Program]) -> Vec<(String, Result<Told>)> {
    if let [program] = programs {
        return vec![(program.shown(POINT), tell(store, program))];
    }
    let common = &store.git.common;
    store.git.rest();
    std::thread::scope(|scope| {
        let running: Vec<_> = programs
            .iter()
            .map(|program| {
                let told = scope.spawn(move || tell(&Store::open(common)?, program));
                (program.shown(POINT), told)
            })
            .collect();
        running
            .into_iter()
            .map(|(shown, told)| {
                let told = told
                    .join()
                    .unwrap_or_else(|_| err("internal", "送事件的线程异常退出"));
                (shown, told)
            })
            .collect()
    })
}

/// Hand over what is owed. One at a time: a second one returns at once.
/// `told`: how many events each program took.
pub fn run(store: &Store) -> Result<Value> {
    let mut told = Map::new();
    let mut skip = BTreeSet::new();
    loop {
        let Some(lock) = aigit_core::locks::LockGuard::try_take(&store.dir.join(LOCK))? else {
            return Ok(json!({"running": true, "told": told}));
        };
        // Only the one holding the lock tells: what is in `tmp/` is left
        // by one that was killed.
        hook::sweep(&store.dir, "event-", std::time::Duration::ZERO);
        let programs: Vec<hook::Program> = hook::programs(store, POINT, KEY)?
            .into_iter()
            .filter(|program| !skip.contains(&program.name))
            .collect();
        let mut first_error = None;
        for (program, (shown, result)) in programs.iter().zip(tell_all(store, &programs)) {
            let count = match result {
                Ok(Told::All(count)) => count,
                Ok(Told::Failed(count)) => {
                    skip.insert(program.name.clone());
                    count
                }
                Ok(Told::Later) => {
                    skip.insert(program.name.clone());
                    0
                }
                Err(e) => {
                    skip.insert(program.name.clone());
                    first_error.get_or_insert(e);
                    0
                }
            };
            let sum = told.entry(shown).or_insert(json!(0));
            *sum = json!(sum.as_u64().unwrap_or(0) + count as u64);
        }
        drop(lock);
        if let Some(e) = first_error {
            return Err(e);
        }
        // Events may have come while we were letting go, to someone who found the lock taken.
        if !events_due(store, &skip)? {
            return Ok(json!({"running": false, "told": told}));
        }
    }
}

/// After a command (or request stream line): if anyone in `names` is owed
/// matching events, start a program that hands them over. Nobody waits for it.
/// While one is handing over none is started: that one looks again before it
/// ends (`run`), and what this command left is there for it to find.
pub fn kick(store: &Store, names: &[String]) {
    if names.is_empty() || std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    if !events_due_for(store, names, &BTreeSet::new()).unwrap_or(false) {
        return;
    }
    // Let go at once, before the one we start asks for it.
    let taken = |lock: File| matches!(try_take(&lock), Ok(false));
    if lock_at(&store.dir.join(LOCK)).is_ok_and(taken) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let common = &store.git.common;
    let at = common.to_string_lossy().into_owned();
    let log = store.dir.join("plugin.log");
    if let Err(e) = platform::spawn_detached(&exe, &["-C", &at, "plugin", "run"], common, &log) {
        eprintln!("aigit: 没能启动送事件的程序：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::wait;

    #[test]
    fn a_program_that_keeps_failing_is_tried_less_and_less_often() {
        assert_eq!(
            [0, 1, 2, 3].map(|tries| wait(60, tries)),
            [60, 60, 120, 240]
        );
        assert_eq!(wait(60, 7), 3600);
        assert_eq!(wait(60, 1000), 3600);
        assert_eq!(wait(0, 5), 0);
        assert_eq!(wait(7200, 3), 7200);
    }
}
