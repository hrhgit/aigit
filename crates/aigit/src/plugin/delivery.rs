//! Independent per-subscriber ordered event delivery (`plugin run`).
//!
//! Each subscriber (`hooks/on-event` or a name in `aigit.onEvent`) holds its
//! own lock in `<data_dir>/event-locks/`, keeps its own cursor (`event_seen:<name>`)
//! and failure backoff (`event_failed:<name>`), uses isolated scratch files in
//! `<data_dir>/tmp/`, confirms progress conditionally, and rechecks after
//! releasing its lock so no slow subscriber delays another subscriber's next
//! batch and no event is lost across unlock windows.
use super::locks::{self, SharedEventLock, SubscriberLock};
use super::{
    BATCH, FAILED, KEY, POINT, SEEN, ensure_noticed, exec, failure_applies, failure_raw,
    is_registered, retry_at, seen, subscribed_events, subscriber_due,
};
use crate::center::Center;
use aigit_core::error::{Result, err};
use aigit_core::platform::{self, now, test_pause};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::time::Duration;

enum PassOutcome {
    Done(usize),
    Changed(usize),
    Unregistered(usize),
    Failed(usize),
    Later,
}

enum AdvanceOutcome {
    Advanced,
    NoChange,
    Changed,
}

enum BatchSettle {
    Confirmed(i64),
    Failed,
    Changed,
    Unregistered,
}

struct Batch {
    events: Vec<Value>,
    next: i64,
}

struct LockedSubscriber {
    at: i64,
    failed: Option<(String, Value)>,
    kinds: Vec<String>,
}

fn fetch_batch(center: &Center, at: i64, kinds: &[String]) -> Result<Batch> {
    let req = if kinds.is_empty() {
        json!({"op": "events", "since": at, "limit": BATCH})
    } else {
        json!({"op": "events", "since": at, "limit": BATCH, "kinds": kinds})
    };
    let batch = center.ask(req)?;
    let events = batch["events"].as_array().cloned().unwrap_or_default();
    let next = batch["next"].as_i64().unwrap_or(at);
    Ok(Batch { events, next })
}

/// Advance `event_seen:<name>` past trailing unmatched filtered events while
/// holding `<name>`'s subscriber lock, re-verifying fresh registration and
/// subscription filter before the conditional write.
fn advance_unmatched_held(
    center: &Center,
    name: &str,
    at: i64,
    next: i64,
    expected_kinds: &[String],
    clear_failed: bool,
) -> Result<AdvanceOutcome> {
    if next <= at {
        return Ok(AdvanceOutcome::NoChange);
    }
    center.git.rest();
    if !is_registered(center, name)? || subscribed_events(center, name)? != expected_kinds {
        return Ok(AdvanceOutcome::Changed);
    }
    let key = format!("{SEEN}:{name}");
    let at_text = at.to_string();
    let next_text = next.to_string();
    let updated = if clear_failed {
        let note = format!("{FAILED}:{name}");
        center
            .cli
            .cas_and_delete(&key, Some(&at_text), &next_text, &note)?
    } else {
        center.cli.cas(&key, Some(&at_text), &next_text)?
    };
    Ok(if updated {
        AdvanceOutcome::Advanced
    } else {
        AdvanceOutcome::Changed
    })
}

/// Safely advance an idle filtered subscriber's cursor from outside a delivery
/// pass (e.g. `plugin::kick` or post-unlock recheck) by briefly taking its own
/// subscriber lock first.
pub(super) fn advance_unmatched_locked(
    center: &Center,
    name: &str,
    at: i64,
    next: i64,
    expected_kinds: &[String],
) -> Result<()> {
    if next <= at {
        return Ok(());
    }
    let Some(_shared) = SharedEventLock::try_take(&center.dir)? else {
        return Ok(());
    };
    let Some(_lock) = SubscriberLock::try_take(&center.dir, name)? else {
        return Ok(());
    };
    let _ = advance_unmatched_held(center, name, at, next, expected_kinds, false)?;
    Ok(())
}

/// Confirm or record failure after one callback run while holding `<name>`'s lock.
#[allow(clippy::too_many_arguments)]
fn settle_batch_result(
    center: &Center,
    name: &str,
    at: i64,
    next_seen: i64,
    first_seq: Option<i64>,
    kinds: &[String],
    failed: Option<&(String, Value)>,
    why: Option<String>,
) -> Result<BatchSettle> {
    center.git.rest();
    if !is_registered(center, name)? {
        return Ok(BatchSettle::Unregistered);
    }
    if subscribed_events(center, name)? != kinds {
        return Ok(BatchSettle::Changed);
    }
    let note = format!("{FAILED}:{name}");
    match why {
        None => {
            platform::failpoint("tell_before_confirm");
            let seen_key = format!("{SEEN}:{name}");
            let at_text = at.to_string();
            let next_text = next_seen.to_string();
            let updated = if failed.is_some() {
                center
                    .cli
                    .cas_and_delete(&seen_key, Some(&at_text), &next_text, &note)?
            } else {
                center.cli.cas(&seen_key, Some(&at_text), &next_text)?
            };
            if !updated {
                return Ok(BatchSettle::Changed);
            }
            Ok(BatchSettle::Confirmed(next_seen))
        }
        Some(why) => {
            if seen(center, name)? != Some(at) {
                return Ok(BatchSettle::Changed);
            }
            let tries = failed.and_then(|(_, f)| f["tries"].as_i64()).unwrap_or(0);
            let record = json!({
                "seq": first_seq,
                "time": now(),
                "tries": tries + 1,
                "why": why,
            })
            .to_string();
            let expected_failed = failed.map(|(raw, _)| raw.as_str());
            if !center.cli.cas(&note, expected_failed, &record)? {
                return Ok(BatchSettle::Changed);
            }
            platform::failpoint("tell_after_fail_write");
            center.git.rest();
            if !is_registered(center, name)? || seen(center, name)? != Some(at) {
                let _ = center.cli.delete(&note);
                return Ok(BatchSettle::Changed);
            }
            Ok(BatchSettle::Failed)
        }
    }
}

fn invoke_subscriber(
    center: &Center,
    name: &str,
    lock: &SubscriberLock,
    places: &exec::Places,
    scratch: &Path,
    input: &str,
    limit: Duration,
) -> Result<Option<String>> {
    let program = exec::resolve_one(center, POINT, KEY, name);
    let why = match program.command(POINT, exec::Called::OnEvent, places) {
        Err(why) => Some(why.message),
        Ok(mut cmd) => {
            cmd.current_dir(&center.git.common);
            if let Some(env) = lock.0.child_env() {
                cmd.env(platform::ENV, env);
            }
            center.done();
            exec::run(cmd, scratch, input, limit, &|| Ok(false))?.failure(limit, 2000)
        }
    };
    Ok(why)
}

fn prepare_locked_subscriber(
    center: &Center,
    name: &str,
) -> Result<std::result::Result<LockedSubscriber, PassOutcome>> {
    exec::sweep(&center.dir, &locks::scratch_prefix(name), Duration::ZERO);
    center.git.rest();
    if !is_registered(center, name)? {
        return Ok(Err(PassOutcome::Unregistered(0)));
    }
    let at = match seen(center, name)? {
        Some(at) => at,
        None => {
            ensure_noticed(center, &[name.to_string()])?;
            let Some(at) = seen(center, name)? else {
                return Ok(Err(PassOutcome::Done(0)));
            };
            at
        }
    };
    let failed = match failure_raw(center, name) {
        Some((raw, val)) if failure_applies(&val, at) => Some((raw, val)),
        Some(_) => {
            let _ = center.cli.delete(&format!("{FAILED}:{name}"));
            None
        }
        None => None,
    };
    if failed
        .as_ref()
        .is_some_and(|(_, f)| now() < retry_at(center, f))
    {
        return Ok(Err(PassOutcome::Later));
    }
    let kinds = subscribed_events(center, name)?;
    if !kinds.is_empty() {
        let _ = center.main_info(false)?;
    }
    Ok(Ok(LockedSubscriber { at, failed, kinds }))
}

/// Re-verify registration, subscription filter, and cursor right before
/// launching a callback so a subscriber removed, reinstalled, or refiltered
/// after `fetch_batch` is never invoked with a stale batch.
fn verify_before_invoke(
    center: &Center,
    name: &str,
    at: i64,
    kinds: &[String],
    told: usize,
) -> Result<Option<PassOutcome>> {
    if seen(center, name)? != Some(at) {
        return Ok(Some(PassOutcome::Changed(told)));
    }
    center.git.rest();
    if !is_registered(center, name)? {
        return Ok(Some(PassOutcome::Unregistered(told)));
    }
    if subscribed_events(center, name)? != kinds {
        return Ok(Some(PassOutcome::Changed(told)));
    }
    Ok(None)
}

/// Deliver all owed batches for one subscriber while holding its exclusive lock.
fn deliver_while_locked(center: &Center, name: &str, lock: &SubscriberLock) -> Result<PassOutcome> {
    let mut state = match prepare_locked_subscriber(center, name)? {
        Ok(state) => state,
        Err(outcome) => return Ok(outcome),
    };
    let places = exec::Places::of(center);
    let limit = center.git.config_secs("aigit.eventTimeout", 60);
    let scratch = exec::scratch(&center.dir, &locks::scratch_name(name))?;
    let mut told = 0usize;

    loop {
        center.git.rest();
        if !is_registered(center, name)? {
            return Ok(PassOutcome::Unregistered(told));
        }
        if seen(center, name)? != Some(state.at) {
            return Ok(PassOutcome::Changed(told));
        }
        let cur_kinds = subscribed_events(center, name)?;
        if cur_kinds != state.kinds {
            state.kinds = cur_kinds;
            if !state.kinds.is_empty() {
                let _ = center.main_info(false)?;
            }
        }
        let batch = fetch_batch(center, state.at, &state.kinds)?;
        if batch.events.is_empty() {
            let clear_failed = state.failed.is_some();
            return Ok(
                match advance_unmatched_held(
                    center,
                    name,
                    state.at,
                    batch.next,
                    &state.kinds,
                    clear_failed,
                )? {
                    AdvanceOutcome::Advanced | AdvanceOutcome::NoChange => PassOutcome::Done(told),
                    AdvanceOutcome::Changed => PassOutcome::Changed(told),
                },
            );
        }
        let first_seq = batch.events.first().and_then(|e| e["seq"].as_i64());
        let last_seq = batch
            .events
            .last()
            .and_then(|e| e["seq"].as_i64())
            .unwrap_or(state.at);
        let next_seen = batch.next.max(last_seq);
        let input: String = batch.events.iter().map(|e| format!("{e}\n")).collect();
        test_pause("tell");
        if let Some(early) = verify_before_invoke(center, name, state.at, &state.kinds, told)? {
            return Ok(early);
        }

        let why = invoke_subscriber(center, name, lock, &places, &scratch, &input, limit)?;
        match settle_batch_result(
            center,
            name,
            state.at,
            next_seen,
            first_seq,
            &state.kinds,
            state.failed.as_ref(),
            why,
        )? {
            BatchSettle::Confirmed(confirmed) => {
                state.at = confirmed;
                told += batch.events.len();
                state.failed = None;
            }
            BatchSettle::Failed => return Ok(PassOutcome::Failed(told)),
            BatchSettle::Changed => return Ok(PassOutcome::Changed(told)),
            BatchSettle::Unregistered => return Ok(PassOutcome::Unregistered(told)),
        }
    }
}

/// Drive one subscriber's delivery-and-post-unlock-recheck cycle until caught up,
/// in backoff, unregistered, or handed off to another worker.
fn deliver_subscriber(center: &Center, name: &str, initial_lock: SubscriberLock) -> Result<usize> {
    let mut total_told = 0usize;
    let mut lock_opt = Some(initial_lock);
    loop {
        let lock = match lock_opt.take() {
            Some(g) => g,
            None => match SubscriberLock::try_take(&center.dir, name)? {
                Some(g) => g,
                None => return Ok(total_told),
            },
        };
        let outcome = deliver_while_locked(center, name, &lock)?;
        let should_recheck = match outcome {
            PassOutcome::Done(n) | PassOutcome::Changed(n) | PassOutcome::Unregistered(n) => {
                total_told += n;
                true
            }
            PassOutcome::Failed(n) => {
                total_told += n;
                false
            }
            PassOutcome::Later => false,
        };
        if !should_recheck {
            drop(lock);
            return Ok(total_told);
        }
        test_pause("tell_before_unlock");
        drop(lock);
        test_pause("tell_after_unlock");
        center.done();
        if !subscriber_due(center, name)? {
            return Ok(total_told);
        }
    }
}

/// Deliver owed events to every currently idle subscriber in parallel, skipping
/// busy subscribers (each busy subscriber's active worker rechecks on unlock).
pub fn run(center: &Center) -> Result<Value> {
    if locks::legacy_exclusive_busy(&center.dir) {
        return Ok(json!({"running": true, "told": {}}));
    }
    let names = exec::names(center, POINT, KEY)?;
    if names.is_empty() {
        return Ok(json!({"running": false, "told": {}}));
    }
    let Some(_shared) = SharedEventLock::try_take(&center.dir)? else {
        return Ok(json!({"running": true, "told": {}}));
    };
    let mut acquired: Vec<(String, SubscriberLock)> = Vec::new();
    let mut any_busy = false;
    for name in names {
        match SubscriberLock::try_take(&center.dir, &name)? {
            Some(lock) => acquired.push((name, lock)),
            None => any_busy = true,
        }
    }
    if acquired.is_empty() {
        return Ok(json!({"running": any_busy, "told": {}}));
    }

    let results: Vec<(String, Result<usize>)> = if acquired.len() == 1 {
        let (name, lock) = acquired.pop().expect("single subscriber");
        let shown = exec::shown_name(&name, POINT);
        vec![(shown, deliver_subscriber(center, &name, lock))]
    } else {
        let common = &center.git.common;
        center.done();
        std::thread::scope(|scope| {
            let handles: Vec<_> = acquired
                .into_iter()
                .map(|(name, lock)| {
                    let shown = exec::shown_name(&name, POINT);
                    let handle = scope.spawn(move || {
                        let sub_center = Center::open(common)?;
                        deliver_subscriber(&sub_center, &name, lock)
                    });
                    (shown, handle)
                })
                .collect();
            handles
                .into_iter()
                .map(|(shown, handle)| {
                    let res = handle
                        .join()
                        .unwrap_or_else(|_| err("internal", "送事件的线程异常退出"));
                    (shown, res)
                })
                .collect()
        })
    };

    let mut told = Map::new();
    let mut first_error = None;
    for (shown, result) in results {
        match result {
            Ok(count) => {
                told.insert(shown, json!(count as u64));
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }
    Ok(json!({"running": any_busy, "told": told}))
}

pub fn run_text(r: &Value) -> String {
    let told = r["told"].as_object().into_iter().flatten();
    let sum: u64 = told.filter_map(|(_, n)| n.as_u64()).sum();
    if r["running"] == true {
        if sum > 0 {
            format!("交出了 {sum} 个事件（另有订阅者正在投递）")
        } else {
            "已经有一个程序在送事件".to_string()
        }
    } else {
        format!("交出了 {sum} 个事件")
    }
}
