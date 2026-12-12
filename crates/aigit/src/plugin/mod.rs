//! Plugins that are told what happened (`on-event`) and plugin registration
//! / dispatch (`manage.rs`).
//!
//! Not in the kernel: the kernel records events, and whoever wants them reads
//! them (`op: "events"`). Any command that leaves events behind starts it, so a
//! plugin needs no process of its own that stays up: it hands the events not
//! handed over yet to `hooks/on-event` and to every plugin named in
//! `aigit.onEvent` (filtered by optional `aigit.<name>.events` subscriptions),
//! locking and confirming each subscriber independently.
//!
//! Missing-value semantics in `cli/state.db`:
//! - `event_seen:<plugin>`: treated as newly registered; initialized to the
//!   current newest event sequence (no historical replay).
//! - `event_failed:<plugin>`: treated as healthy; retries delivery immediately.
mod delivery;
pub(crate) mod exec;
pub(crate) mod locate;
mod locks;
mod manage;
pub(crate) mod pre_land;
mod unknown;

pub use delivery::{run, run_text};
pub use locks::run_busy_before_prepare;
pub use manage::{
    Points, add, add_text, external_commands, list, list_text, remove, remove_text, run_external,
};

use crate::center::{Center, MainInfo};
use aigit_core::error::Result;
use aigit_core::platform::{self, now};
use serde_json::{Value, json};

pub const POINT: &str = "on-event";
pub const KEY: &str = "aigit.onEvent";
/// Up to which event a program has been told: `event_seen:<name>`.
const SEEN: &str = "event_seen";
/// The last failure of a program, until it is told again with success.
const FAILED: &str = "event_failed";
/// So many events at a time.
const BATCH: i64 = 1000;

fn seen(center: &Center, name: &str) -> Result<Option<i64>> {
    let text = center.cli.get(&format!("{SEEN}:{name}"))?;
    Ok(text.and_then(|text| text.parse().ok()))
}

fn failure_raw(center: &Center, name: &str) -> Option<(String, Value)> {
    let text = center.cli.get(&format!("{FAILED}:{name}")).ok().flatten()?;
    let val = parse_failure(&text)?;
    Some((text, val))
}

fn failure(center: &Center, name: &str) -> Option<Value> {
    failure_raw(center, name).map(|(_, v)| v)
}

/// Whether a recorded `event_failed:<name>` entry still applies at cursor `at`.
/// An entry with `seq <= at` belongs to an already-confirmed or pre-reinstall
/// batch and must neither block delivery nor appear as an active failure.
pub(super) fn failure_applies(failed: &Value, at: i64) -> bool {
    failed["seq"].as_i64().is_none_or(|seq| seq > at)
}

fn parse_failure(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

fn is_registered(center: &Center, name: &str) -> Result<bool> {
    Ok(exec::names(center, POINT, KEY)?.iter().any(|n| n == name))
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

/// Whether any plugin in `names` subscribes to all event kinds (no filter).
pub fn has_unfiltered(center: &Center, names: &[String]) -> bool {
    names
        .iter()
        .any(|name| subscribed_events(center, name).is_ok_and(|k| k.is_empty()))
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
    if let Some(first) = resp["events"].as_array().and_then(|a| a.first()) {
        let ev_seq = first["seq"].as_i64().unwrap_or(0);
        let ev_kind = first["kind"].as_str().unwrap_or("");
        if filtered
            .iter()
            .any(|(_, at, kinds)| *at < ev_seq && kinds.iter().any(|k| k == ev_kind))
        {
            return Ok(true);
        }
        for (name, at, kinds) in filtered {
            let one = center.ask(json!({
                "op": "events", "since": at, "limit": 1, "kinds": kinds,
            }))?;
            if one["events"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok(true);
            }
            let next = one["next"].as_i64().unwrap_or(*at);
            delivery::advance_unmatched_locked(center, name, *at, next, kinds)?;
        }
        return Ok(false);
    }
    let next = resp["next"].as_i64().unwrap_or(min_at);
    for (name, at, kinds) in filtered {
        delivery::advance_unmatched_locked(center, name, *at, next, kinds)?;
    }
    Ok(false)
}

/// Whether any idle (non-busy) subscriber in `names` is owed matching events
/// and eligible to run now. Always ensures missing `event_seen:*` cursors are
/// initialized synchronously.
fn events_due_for_kick(
    center: &Center,
    names: &[String],
    known_main: Option<&MainInfo>,
    main_exact: bool,
) -> Result<bool> {
    if names.is_empty() {
        return Ok(false);
    }
    let mut keys = Vec::with_capacity(names.len() * 2);
    for name in names {
        keys.push(format!("{SEEN}:{name}"));
        keys.push(format!("{FAILED}:{name}"));
    }
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut state = center.cli.get_many(&key_refs)?;
    let missing: Vec<String> = names
        .iter()
        .filter(|name| {
            state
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
        let Some(at) = state
            .get(&format!("{SEEN}:{name}"))
            .and_then(|t| t.parse::<i64>().ok())
        else {
            continue;
        };
        if state
            .get(&format!("{FAILED}:{name}"))
            .and_then(|t| parse_failure(t))
            .filter(|f| failure_applies(f, at))
            .is_some_and(|f| cur_now < retry_at(center, &f))
        {
            continue;
        }
        if main_exact && known_main.is_some_and(|m| m.last_event <= at) {
            continue;
        }
        if locks::is_busy(&center.dir, name) {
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

/// Post-unlock recheck for a single subscriber: returns `true` when `name` is
/// still registered, not in backoff, and owed matching events.
fn subscriber_due(center: &Center, name: &str) -> Result<bool> {
    if !is_registered(center, name)? {
        return Ok(false);
    }
    let at = match seen(center, name)? {
        Some(at) => at,
        None => {
            ensure_noticed(center, &[name.to_string()])?;
            let Some(at) = seen(center, name)? else {
                return Ok(false);
            };
            at
        }
    };
    if failure(center, name)
        .filter(|f| failure_applies(f, at))
        .is_some_and(|f| now() < retry_at(center, &f))
    {
        return Ok(false);
    }
    let kinds = subscribed_events(center, name)?;
    if kinds.is_empty() {
        return unfiltered_events_due(center, at, None, false);
    }
    let one = center.ask(json!({
        "op": "events", "since": at, "limit": 1, "kinds": kinds,
    }))?;
    if one["events"].as_array().is_some_and(|a| !a.is_empty()) {
        return Ok(true);
    }
    let next = one["next"].as_i64().unwrap_or(at);
    delivery::advance_unmatched_locked(center, name, at, next, &kinds)?;
    Ok(false)
}

/// After a command (or request stream line): if any idle subscriber in `names`
/// is owed matching events, start `aigit plugin run` in the background. Busy
/// subscribers are skipped here and recheck after releasing their own locks.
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
    if !events_due_for_kick(center, names, known_main, main_exact).unwrap_or(false) {
        return;
    }
    if defer_spawn || locks::legacy_exclusive_busy(&center.dir) {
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
