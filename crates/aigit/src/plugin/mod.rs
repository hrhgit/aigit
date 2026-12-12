//! Plugins that are told what happened (`on-event`) and plugin registration
//! / dispatch (`manage.rs`).
//!
//! Not in the kernel: the kernel records events, and whoever wants them reads
//! them (`op: "events"`). Any command that leaves events behind starts it, so a
//! plugin needs no process of its own that stays up: it hands the events not
//! handed over yet to `hooks/on-event` and to every plugin named in
//! `aigit.onEvent` (filtered by optional `aigit.<name>.events` subscriptions).
//!
//! Missing-value semantics in `cli/state.db`:
//! - `event_seen:<plugin>`: treated as newly registered; initialized to the
//!   current newest event sequence (no historical replay).
//! - `event_failed:<plugin>`: treated as healthy; retries delivery immediately.
pub(crate) mod exec;
pub(crate) mod locate;
mod manage;
pub(crate) mod pre_land;
mod unknown;

pub use manage::{
    Points, add, add_text, external_commands, list, list_text, remove, remove_text, run_external,
};

use crate::center::{Center, MainInfo};
use aigit_core::error::{Result, err};
use aigit_core::platform::{self, LockGuard, lock_at, now, test_pause, try_take};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs::File;

pub const POINT: &str = "on-event";
pub const KEY: &str = "aigit.onEvent";
/// Up to which event a program has been told: `event_seen:<name>`.
const SEEN: &str = "event_seen";
/// The last failure of a program, until it is told again with success.
const FAILED: &str = "event_failed";
pub const LOCK: &str = "event.lock";
/// So many events at a time.
const BATCH: i64 = 1000;

fn seen(center: &Center, name: &str) -> Result<Option<i64>> {
    let text = center.cli.get(&format!("{SEEN}:{name}"))?;
    Ok(text.and_then(|text| text.parse().ok()))
}

fn failure(center: &Center, name: &str) -> Option<Value> {
    let text = center.cli.get(&format!("{FAILED}:{name}")).ok().flatten()?;
    parse_failure(&text)
}

fn parse_failure(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// Event kinds subscribed by plugin `name` (`aigit.<name>.events`).
/// Empty means all event kinds (including for `hooks/on-event`).
fn subscribed_events(center: &Center, name: &str) -> Result<Vec<String>> {
    if name.is_empty() || !exec::plain(name) {
        return Ok(Vec::new());
    }
    let mut kinds = Vec::new();
    for kind in center.git.config_all(&exec::events_key(name))? {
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
fn retry_at(center: &Center, failed: &Value) -> i64 {
    let step = center.git.config_secs("aigit.eventRetry", 60).as_secs() as i64;
    let wait = wait(step, failed["tries"].as_i64().unwrap_or(1));
    failed["time"].as_i64().unwrap_or(0).saturating_add(wait)
}

/// Ensure every `on-event` program in `names` has an initial `event_seen:<name>`
/// cursor in `cli/state.db`, pointing at the current durable `last_event` (no
/// historical replay). Safe under concurrency (`INSERT OR IGNORE`).
pub fn ensure_noticed(center: &Center, names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = names.iter().map(|n| format!("{SEEN}:{n}")).collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let existing = center.cli.get_many(&key_refs)?;
    let missing: Vec<&str> = keys
        .iter()
        .filter(|k| !existing.contains_key(k.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        // Ask the kernel for a durable `last_event` before recording the initial
        // cursor in `cli/state.db`, so a power cut never reuses the sequence number.
        let last = center.main_info(false)?.last_event.to_string();
        let pairs: Vec<(&str, &str)> = missing.into_iter().map(|k| (k, last.as_str())).collect();
        center.cli.set_new_many(&pairs)?;
    }
    Ok(())
}

/// Current `on-event` program names (without writing initial cursors).
pub fn on_event_names(center: &Center) -> Result<Vec<String>> {
    exec::names(center, POINT, KEY)
}

/// When a command starts (or `aigit init` finishes): whoever is named and
/// has not been seen before is told of what happens from here on, this
/// command's own events included. Returns the current `on-event` program names.
pub fn notice(center: &Center) -> Result<Vec<String>> {
    let names = on_event_names(center)?;
    ensure_noticed(center, &names)?;
    Ok(names)
}

fn advance_seen(center: &Center, name: &str, from: i64, to: i64) -> Result<()> {
    if to > from {
        let key = format!("{SEEN}:{name}");
        let _ = center
            .cli
            .cas(&key, Some(&from.to_string()), &to.to_string())?;
    }
    Ok(())
}

/// Whether any plugin in `names` subscribes to all event kinds (no filter).
pub fn has_unfiltered(center: &Center, names: &[String]) -> bool {
    names
        .iter()
        .any(|name| subscribed_events(center, name).is_ok_and(|k| k.is_empty()))
}

/// Is anyone in `names` owed matching events, and is it time to hand them over?
/// Coalesces CLI state reads and kernel `op: "events"` probes so unmatched
/// events never trigger a WAL fsync or extra queries.
fn events_due_for(
    center: &Center,
    names: &[String],
    skip: &BTreeSet<String>,
    known_main: Option<&MainInfo>,
    main_exact: bool,
) -> Result<bool> {
    if names.is_empty() {
        return Ok(false);
    }
    let mut keys = Vec::with_capacity(names.len() * 2);
    for name in names {
        if !skip.contains(name) {
            keys.push(format!("{SEEN}:{name}"));
            keys.push(format!("{FAILED}:{name}"));
        }
    }
    if keys.is_empty() {
        return Ok(false);
    }
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut state = center.cli.get_many(&key_refs)?;
    let missing: Vec<String> = names
        .iter()
        .filter(|name| {
            !skip.contains(*name)
                && state
                    .get(&format!("{SEEN}:{name}"))
                    .and_then(|t| t.parse::<i64>().ok())
                    .is_none()
        })
        .cloned()
        .collect();
    if !missing.is_empty() {
        ensure_noticed(center, &missing)?;
        let added_keys: Vec<String> = missing.iter().map(|n| format!("{SEEN}:{n}")).collect();
        let added_refs: Vec<&str> = added_keys.iter().map(String::as_str).collect();
        state.extend(center.cli.get_many(&added_refs)?);
    }
    let mut unfiltered_min: Option<i64> = None;
    let mut filtered: Vec<(&str, i64, Vec<String>)> = Vec::new();
    let cur_now = now();

    for name in names {
        if skip.contains(name) {
            continue;
        }
        let Some(at) = state
            .get(&format!("{SEEN}:{name}"))
            .and_then(|t| t.parse::<i64>().ok())
        else {
            continue;
        };
        if state
            .get(&format!("{FAILED}:{name}"))
            .and_then(|t| parse_failure(t))
            .is_some_and(|f| cur_now < retry_at(center, &f))
        {
            continue;
        }
        let kinds = subscribed_events(center, name)?;
        if kinds.is_empty() {
            unfiltered_min = Some(unfiltered_min.map_or(at, |m| m.min(at)));
        } else {
            filtered.push((name.as_str(), at, kinds));
        }
    }

    if let Some(min_at) = unfiltered_min
        && unfiltered_events_due(center, min_at, known_main, main_exact)?
    {
        return Ok(true);
    }
    if filtered.is_empty() {
        return Ok(false);
    }
    filtered_events_due(center, &filtered)
}

fn unfiltered_events_due(
    center: &Center,
    min_at: i64,
    known_main: Option<&MainInfo>,
    main_exact: bool,
) -> Result<bool> {
    if let Some(m) = known_main {
        if m.last_event > min_at {
            return Ok(true);
        }
        if main_exact {
            return Ok(false);
        }
    }
    let resp = center.ask(json!({"op": "events", "since": min_at, "limit": 1}))?;
    Ok(resp["events"].as_array().is_some_and(|e| !e.is_empty()))
}

fn filtered_events_due(center: &Center, filtered: &[(&str, i64, Vec<String>)]) -> Result<bool> {
    let min_at = filtered.iter().map(|(_, at, _)| *at).min().unwrap_or(0);
    let mut union: Vec<String> = Vec::new();
    for (_, _, kinds) in filtered {
        for k in kinds {
            if !union.contains(k) {
                union.push(k.clone());
            }
        }
    }
    let resp = center.ask(json!({
        "op": "events", "since": min_at, "limit": 1, "kinds": union,
    }))?;
    let list = resp["events"].as_array();
    if let Some(first) = list.and_then(|a| a.first()) {
        let ev_seq = first["seq"].as_i64().unwrap_or(0);
        let ev_kind = first["kind"].as_str().unwrap_or("");
        if filtered
            .iter()
            .any(|(_, at, kinds)| *at < ev_seq && kinds.iter().any(|k| k == ev_kind))
        {
            return Ok(true);
        }
        // Multiple filtered plugins at different cursors: check each remaining one individually.
        for (name, at, kinds) in filtered {
            let one = center.ask(json!({
                "op": "events", "since": at, "limit": 1, "kinds": kinds,
            }))?;
            if one["events"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok(true);
            }
            let next = one["next"].as_i64().unwrap_or(*at);
            advance_seen(center, name, *at, next)?;
        }
        return Ok(false);
    }
    let next = resp["next"].as_i64().unwrap_or(min_at);
    for (name, at, _) in filtered {
        advance_seen(center, name, *at, next)?;
    }
    Ok(false)
}

enum Told {
    /// So many events, and it has them all now.
    All(usize),
    /// So many events, and then it failed.
    Failed(usize),
    /// It failed not long ago, and is left alone for now.
    Later,
}

/// Fetch the next batch of events for `program` after `at` via `op: "events"`.
/// The kernel guarantees `next` (and every returned event) is durable before
/// returning. Returns `Ok(None)` when no matching events remain (after
/// advancing `event_seen:<name>` past any trailing unmatched durable events).
fn next_batch(
    center: &Center,
    name: &str,
    at: i64,
    kinds: &[String],
) -> Result<Option<(Vec<Value>, i64)>> {
    let req = if kinds.is_empty() {
        json!({"op": "events", "since": at, "limit": BATCH})
    } else {
        json!({"op": "events", "since": at, "limit": BATCH, "kinds": kinds})
    };
    let batch = center.ask(req)?;
    let list = batch["events"].as_array().cloned().unwrap_or_default();
    let next = batch["next"].as_i64().unwrap_or(at);
    if list.is_empty() {
        advance_seen(center, name, at, next)?;
        return Ok(None);
    }
    let last = list.last().and_then(|e| e["seq"].as_i64()).unwrap_or(at);
    Ok(Some((list, next.max(last))))
}

/// Hand one program what it is owed, a batch at a time. The place it has
/// got to moves only when it says it took a batch (it ends with success):
/// after a failure or a crash of ours it is handed the same events again.
fn tell(center: &Center, program: &exec::Program) -> Result<Told> {
    let name = &program.name;
    let mut at = match seen(center, name)? {
        Some(at) => at,
        None => {
            ensure_noticed(center, std::slice::from_ref(name))?;
            let Some(at) = seen(center, name)? else {
                return Ok(Told::All(0));
            };
            at
        }
    };
    let mut failed = failure(center, name);
    if failed.as_ref().is_some_and(|f| now() < retry_at(center, f)) {
        return Ok(Told::Later);
    }
    let kinds = subscribed_events(center, name)?;
    let places = exec::Places::of(center);
    let limit = center.git.config_secs("aigit.eventTimeout", 60);
    let part = Some(name.as_str()).filter(|n| !n.is_empty());
    let scratch = exec::scratch(&center.dir, &format!("event-{}", part.unwrap_or("hook")))?;
    let mut told = 0;
    loop {
        let Some((events, next_seen)) = next_batch(center, name, at, &kinds)? else {
            return Ok(Told::All(told));
        };
        let first = events.first().and_then(|e| e["seq"].as_i64());
        let input: String = events.iter().map(|event| format!("{event}\n")).collect();
        test_pause("tell");
        // It holds nothing of ours and may run any command of ours
        // (`exec::Called::OnEvent`).
        let why = match program.command(POINT, exec::Called::OnEvent, &places) {
            Err(why) => Some(why.message),
            Ok(mut cmd) => {
                cmd.current_dir(&center.git.common);
                center.done(); // it may run for a while
                exec::run(cmd, &scratch, &input, limit, &|| Ok(false))?.failure(limit, 2000)
            }
        };
        let note = format!("{FAILED}:{name}");
        match why {
            None => {
                let seen_key = format!("{SEEN}:{name}");
                let next_text = next_seen.to_string();
                let at_text = at.to_string();
                center
                    .cli
                    .cas_and_delete(&seen_key, Some(&at_text), &next_text, &note)?;
                at = next_seen;
                told += events.len();
                failed = None; // a failure after this one is the first in a row
            }
            Some(why) => {
                let tries = failed.as_ref().and_then(|f| f["tries"].as_i64());
                let tries = tries.unwrap_or(0);
                let record = json!({"seq": first, "time": now(), "tries": tries + 1, "why": why});
                center.cli.set(&note, &record.to_string())?;
                return Ok(Told::Failed(told));
            }
        }
    }
}

/// Tell every program in `programs` what it is owed, all at once: one that
/// takes long (up to `aigit.eventTimeout`) holds up none of the others.
/// Each is told with a center handle of its own (not shared between threads);
/// what each has been told is kept under its own name.
fn tell_all(center: &Center, programs: &[exec::Program]) -> Vec<(String, Result<Told>)> {
    if let [program] = programs {
        return vec![(program.shown(POINT), tell(center, program))];
    }
    let common = &center.git.common;
    center.done();
    std::thread::scope(|scope| {
        let running: Vec<_> = programs
            .iter()
            .map(|program| {
                let told = scope.spawn(move || tell(&Center::open(common)?, program));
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
pub fn run(center: &Center, mut initial_lock: Option<LockGuard>) -> Result<Value> {
    let mut told = Map::new();
    let mut skip = BTreeSet::new();
    let mut first_pass = true;
    loop {
        let lock = match initial_lock.take() {
            Some(g) => g,
            None => match LockGuard::try_take(&center.lock_path(LOCK))? {
                Some(g) => g,
                None => {
                    if first_pass {
                        return Ok(json!({"running": true, "told": told}));
                    }
                    return Ok(json!({"running": false, "told": told}));
                }
            },
        };
        first_pass = false;
        // Only the one holding the lock tells: what is in `tmp/` is left
        // by one that was killed.
        exec::sweep(&center.dir, "event-", std::time::Duration::ZERO);
        let programs: Vec<exec::Program> = exec::programs(center, POINT, KEY)?
            .into_iter()
            .filter(|program| !skip.contains(&program.name))
            .collect();
        // When any plugin filters by event kinds, flush the durability watermark
        // once via `op: "main"` so `op: "events"` can advance `next` past
        // trailing unmatched events all the way to the current newest event.
        let has_filtered = programs
            .iter()
            .any(|p| subscribed_events(center, &p.name).is_ok_and(|k| !k.is_empty()));
        if has_filtered {
            let _ = center.main_info(false)?;
        }
        let mut first_error = None;
        for (program, (shown, result)) in programs.iter().zip(tell_all(center, &programs)) {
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
        center.done();
        // Events may have come while we were letting go, to someone who found the lock taken.
        let names = exec::names(center, POINT, KEY)?;
        if !events_due_for(center, &names, &skip, None, false)? {
            return Ok(json!({"running": false, "told": told}));
        }
    }
}

/// After a command (or request stream line): if anyone in `names` is owed
/// matching events, start a program that hands them over. Nobody waits for it.
/// While one is handing over none is started: that one looks again before it
/// ends (`run`), and what this command left is there for it to find.
///
/// When `defer_spawn` is true (a spread-only runner was just kicked), still
/// run `events_due_for` so missing `event_seen:*` cursors are initialized
/// synchronously, but let that runner's exit spawn `plugin run` after `spread`.
pub fn kick(
    center: &Center,
    names: &[String],
    known_main: Option<&MainInfo>,
    main_exact: bool,
    defer_spawn: bool,
) {
    if names.is_empty() || std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    if !events_due_for(center, names, &BTreeSet::new(), known_main, main_exact).unwrap_or(false) {
        return;
    }
    if defer_spawn {
        return;
    }
    // Let go at once, before the one we start asks for it.
    let taken = |lock: File| matches!(try_take(&lock), Ok(false));
    if lock_at(&center.lock_path(LOCK)).is_ok_and(taken) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let common = &center.git.common;
    let at = common.to_string_lossy().into_owned();
    let log = center.dir.join("plugin.log");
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
