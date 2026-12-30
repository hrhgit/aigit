//! Per-subscriber event state in `cli/state.db` and git config: registration,
//! kind filters, durable cursors (`event_seen:<name>`), and retry backoff
//! (`event_failed:<name>`).
use super::{KEY, POINT};
use crate::center::{Center, MainInfo};
use crate::plugin::{exec, locate};
use aigit_core::error::Result;
use aigit_core::platform::{self, now};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Up to which event a program has been told: `event_seen:<name>`.
const SEEN: &str = "event_seen";
/// The last failure of a program, until it is told again with success.
const FAILED: &str = "event_failed";

fn seen_key(name: &str) -> String {
    format!("{SEEN}:{name}")
}

fn failed_key(name: &str) -> String {
    format!("{FAILED}:{name}")
}

pub(super) struct Failure {
    pub(super) raw: String,
    pub(super) value: Value,
}

pub(super) struct ReadyCursor<'a> {
    pub(super) name: &'a str,
    pub(super) at: i64,
}

pub(in crate::plugin) struct SubscriberStatus {
    pub(in crate::plugin) behind: i64,
    pub(in crate::plugin) failed: Option<Value>,
    pub(in crate::plugin) events: Vec<String>,
}

pub(super) fn seen(center: &Center, name: &str) -> Result<Option<i64>> {
    let text = center.cli.get(&seen_key(name))?;
    Ok(text.and_then(|text| text.parse().ok()))
}

pub(super) fn ensure_seen(center: &Center, name: &str) -> Result<Option<i64>> {
    if let Some(at) = seen(center, name)? {
        return Ok(Some(at));
    }
    ensure_noticed(center, &[name.to_string()])?;
    seen(center, name)
}

fn parse_failure(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// Whether a recorded `event_failed:<name>` entry still applies at cursor `at`.
/// An entry with `seq <= at` belongs to an already-confirmed or pre-reinstall
/// batch and must neither block delivery nor appear as an active failure.
fn failure_applies(failed: &Value, at: i64) -> bool {
    failed["seq"].as_i64().is_none_or(|seq| seq > at)
}

fn failure_raw(center: &Center, name: &str) -> Option<Failure> {
    let raw = center.cli.get(&failed_key(name)).ok().flatten()?;
    let value = parse_failure(&raw)?;
    Some(Failure { raw, value })
}

pub(super) fn active_failure(
    center: &Center,
    name: &str,
    at: i64,
    prune_stale: bool,
) -> Option<Failure> {
    match failure_raw(center, name) {
        Some(f) if failure_applies(&f.value, at) => Some(f),
        Some(_) => {
            if prune_stale {
                let _ = center.cli.delete(&failed_key(name));
            }
            None
        }
        None => None,
    }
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

pub(super) fn in_backoff(center: &Center, failed: &Value, cur_now: i64) -> bool {
    cur_now < retry_at(center, failed)
}

pub(super) fn is_registered(center: &Center, name: &str) -> Result<bool> {
    Ok(exec::names(center, POINT, KEY)?.iter().any(|n| n == name))
}

/// Event kinds subscribed by plugin `name` (`aigit.<name>.events`).
/// Empty means all event kinds (including for `hooks/on-event`).
pub(super) fn subscribed_events(center: &Center, name: &str) -> Result<Vec<String>> {
    if name.is_empty() || !exec::plain(name) {
        return Ok(Vec::new());
    }
    let mut kinds = Vec::new();
    for kind in center.git.config_all(&locate::events_key(name))? {
        add_kind(&mut kinds, &kind);
    }
    Ok(kinds)
}

fn add_kind(kinds: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if value.is_empty() {
        kinds.clear();
    } else if !kinds.iter().any(|kind| kind == value) {
        kinds.push(value.to_owned());
    }
}

/// Read just the subscriptions needed for this scheduling decision. Delivery
/// and cursor updates still recheck the individual subscription under lock.
pub(super) fn subscriptions<'a>(
    center: &Center,
    names: impl Iterator<Item = &'a str>,
) -> Result<HashMap<&'a str, Vec<String>>> {
    let mut kinds: HashMap<_, _> = names.map(|name| (name, Vec::new())).collect();
    if kinds.len() <= 1 || center.git.has_library() {
        for (name, values) in &mut kinds {
            *values = subscribed_events(center, name)?;
        }
        return Ok(kinds);
    }
    let out = center.git.exec(
        &["config", "--null", "--get-regexp", r"^aigit\..+\.events$"],
        &[],
        None,
    )?;
    if out.code > 1 || out.code < 0 {
        return aigit_core::error::err("git", format!("读取事件订阅失败：{}", out.stderr.trim()));
    }
    for entry in out.stdout.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        if let Some(name) = key
            .strip_prefix("aigit.")
            .and_then(|k| k.strip_suffix(".events"))
            && exec::plain(name)
            && let Some(values) = kinds.get_mut(name)
        {
            add_kind(values, value);
        }
    }
    Ok(kinds)
}

/// Re-read git config and check whether `name` is still registered with `expected_kinds`.
pub(super) fn subscription_matches(
    center: &Center,
    name: &str,
    expected_kinds: &[String],
) -> Result<bool> {
    center.git.rest();
    Ok(is_registered(center, name)? && subscribed_events(center, name)? == expected_kinds)
}

/// Conditionally advance `event_seen:<name>` from `at` to `next`, optionally
/// clearing `event_failed:<name>` in the same transaction.
pub(super) fn advance_seen(
    center: &Center,
    name: &str,
    at: i64,
    next: i64,
    clear_failed: bool,
) -> Result<bool> {
    let key = seen_key(name);
    let at_text = at.to_string();
    let next_text = next.to_string();
    if clear_failed {
        let note = failed_key(name);
        center
            .cli
            .cas_and_delete(&key, Some(&at_text), &next_text, &note)
    } else {
        center.cli.cas(&key, Some(&at_text), &next_text)
    }
}

/// Conditionally record a delivery failure for `name`, guarding against
/// concurrent removal or re-registration.
pub(super) fn record_failure(
    center: &Center,
    name: &str,
    at: i64,
    first_seq: Option<i64>,
    previous: Option<&Failure>,
    why: &str,
) -> Result<bool> {
    if seen(center, name)? != Some(at) {
        return Ok(false);
    }
    let note = failed_key(name);
    let tries = previous
        .and_then(|f| f.value["tries"].as_i64())
        .unwrap_or(0);
    let record = json!({
        "seq": first_seq,
        "time": now(),
        "tries": tries + 1,
        "why": why,
    })
    .to_string();
    let expected = previous.map(|f| f.raw.as_str());
    if !center.cli.cas(&note, expected, &record)? {
        return Ok(false);
    }
    platform::failpoint("tell_after_fail_write");
    center.git.rest();
    if !is_registered(center, name)? || seen(center, name)? != Some(at) {
        let _ = center.cli.delete(&note);
        return Ok(false);
    }
    Ok(true)
}

/// Ensure every `on-event` program in `names` has an initial `event_seen:<name>`
/// cursor in `cli/state.db`, pointing at the current durable `last_event` (no
/// historical replay). Safe under concurrency (`INSERT OR IGNORE`).
pub(crate) fn ensure_noticed(center: &Center, names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = names.iter().map(|n| seen_key(n)).collect();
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
pub(crate) fn on_event_names(center: &Center) -> Result<Vec<String>> {
    exec::names(center, POINT, KEY)
}

/// When a command starts (or `aigit init` finishes): whoever is named and
/// has not been seen before is told of what happens from here on, this
/// command's own events included. Returns the current `on-event` program names.
pub(crate) fn notice(center: &Center) -> Result<Vec<String>> {
    let names = on_event_names(center)?;
    ensure_noticed(center, &names)?;
    Ok(names)
}

/// Whether any plugin in `names` subscribes to all event kinds (no filter).
pub(crate) fn has_unfiltered(center: &Center, names: &[String]) -> bool {
    subscriptions(center, names.iter().map(String::as_str))
        .is_ok_and(|filters| filters.values().any(Vec::is_empty))
}

/// Load cursors and retry state for `names` in one batch, initializing any
/// missing `event_seen:*` synchronously and returning subscribers eligible for
/// delivery now.
pub(super) fn load_ready_cursors<'a>(
    center: &Center,
    names: &'a [String],
    known_main: Option<&MainInfo>,
    main_exact: bool,
) -> Result<Vec<ReadyCursor<'a>>> {
    let mut keys = Vec::with_capacity(names.len() * 2);
    for name in names {
        keys.push(seen_key(name));
        keys.push(failed_key(name));
    }
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut state = center.cli.get_many(&key_refs)?;
    let missing: Vec<String> = names
        .iter()
        .filter(|name| {
            state
                .get(&seen_key(name))
                .and_then(|t| t.parse::<i64>().ok())
                .is_none()
        })
        .cloned()
        .collect();
    if !missing.is_empty() {
        ensure_noticed(center, &missing)?;
        let added_keys: Vec<String> = missing.iter().map(|n| seen_key(n)).collect();
        let added_refs: Vec<&str> = added_keys.iter().map(String::as_str).collect();
        state.extend(center.cli.get_many(&added_refs)?);
    }

    let mut ready = Vec::new();
    let cur_now = now();
    for name in names {
        let Some(at) = state
            .get(&seen_key(name))
            .and_then(|t| t.parse::<i64>().ok())
        else {
            continue;
        };
        if state
            .get(&failed_key(name))
            .and_then(|t| parse_failure(t))
            .filter(|f| failure_applies(f, at))
            .is_some_and(|f| in_backoff(center, &f, cur_now))
        {
            continue;
        }
        if main_exact && known_main.is_some_and(|m| m.last_event <= at) {
            continue;
        }
        ready.push(ReadyCursor {
            name: name.as_str(),
            at,
        });
    }
    Ok(ready)
}

/// Summary of one `on-event` subscriber's delivery status for `aigit plugin ls`.
pub(in crate::plugin) fn subscriber_status(
    center: &Center,
    name: &str,
    last_event: i64,
) -> Result<SubscriberStatus> {
    let at = seen(center, name)?;
    let behind = at.map_or(0, |at| (last_event - at).max(0));
    let failed = failure_raw(center, name)
        .map(|f| f.value)
        .filter(|f| at.is_none_or(|cur| failure_applies(f, cur)));
    let events = subscribed_events(center, name)?;
    Ok(SubscriberStatus {
        behind,
        failed,
        events,
    })
}

/// Initialize cursor (and clear stale failure on fresh install) after registering
/// `name` at `on-event`.
pub(in crate::plugin) fn on_registered(center: &Center, name: &str, fresh: bool) -> Result<()> {
    ensure_noticed(center, &[name.to_string()])?;
    if fresh {
        center.cli.delete(&failed_key(name))?;
    }
    Ok(())
}

/// `cli/state.db` keys owned by one `on-event` subscriber, deleted on removal.
pub(in crate::plugin) fn state_keys(name: &str) -> [String; 2] {
    [seen_key(name), failed_key(name)]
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
