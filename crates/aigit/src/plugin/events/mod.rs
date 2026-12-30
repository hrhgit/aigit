//! Independent per-subscriber ordered event delivery (`on-event` / `plugin run`).
//!
//! Not in the kernel: the kernel records events, and whoever wants them reads
//! them (`op: "events"`). Any command that leaves events behind kicks delivery,
//! so a plugin needs no process of its own that stays up: each subscriber
//! (`hooks/on-event` or a name in `aigit.onEvent`, optionally filtered by
//! `aigit.<name>.events`) holds its own lock in `<data_dir>/event-locks/`,
//! keeps its own cursor (`event_seen:<name>`) and failure backoff
//! (`event_failed:<name>`), uses isolated scratch files in `<data_dir>/tmp/`,
//! confirms progress conditionally, and rechecks after releasing its lock.
//!
//! Missing-value semantics in `cli/state.db`:
//! - `event_seen:<plugin>`: treated as newly registered; initialized to the
//!   current newest event sequence (no historical replay).
//! - `event_failed:<plugin>`: treated as healthy; retries delivery immediately.
mod locks;
mod state;

pub(in crate::plugin) use locks::cleanup_removed_scratch;
pub(crate) use locks::run_busy_before_prepare;
pub(crate) use state::{ensure_noticed, has_unfiltered, notice, on_event_names};
pub(in crate::plugin) use state::{on_registered, state_keys, subscriber_status};

use self::locks::SubscriberLock;
use self::state::Failure;
use super::exec;
use crate::background;
use crate::center::{Center, MainInfo};
use aigit_core::error::{Result, err};
use aigit_core::platform::{self, now, test_pause};
use serde_json::{Map, Value, json};
use std::time::Duration;

pub(crate) const POINT: &str = "on-event";
pub(in crate::plugin) const KEY: &str = "aigit.onEvent";
/// So many events at a time.
const BATCH: i64 = 1000;

struct Batch {
    events: Vec<Value>,
    next: i64,
}

enum PassOutcome {
    /// Pass finished (caught up, subscription/cursor changed, or unregistered):
    /// release lock and recheck whether new work arrived.
    Recheck(usize),
    /// Delivery failed or subscriber is in backoff: release lock without recheck.
    Stop(usize),
}

enum BatchSettle {
    Confirmed(i64),
    Failed,
    Stale,
}

struct LockedSubscriber {
    at: i64,
    failed: Option<Failure>,
    kinds: Vec<String>,
}

fn fetch_events(center: &Center, since: i64, limit: i64, kinds: &[String]) -> Result<Batch> {
    let req = if kinds.is_empty() {
        json!({"op": "events", "since": since, "limit": limit})
    } else {
        json!({"op": "events", "since": since, "limit": limit, "kinds": kinds})
    };
    let batch = center.ask(req)?;
    let events = batch["events"].as_array().cloned().unwrap_or_default();
    let next = batch["next"].as_i64().unwrap_or(since);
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
) -> Result<()> {
    if next <= at || !state::subscription_matches(center, name, expected_kinds)? {
        return Ok(());
    }
    let _ = state::advance_seen(center, name, at, next, clear_failed)?;
    Ok(())
}

/// Safely advance an idle filtered subscriber's cursor from outside a delivery
/// pass (e.g. `kick` or post-unlock recheck) by briefly taking its own
/// subscriber lock first.
fn advance_unmatched_locked(
    center: &Center,
    name: &str,
    at: i64,
    next: i64,
    expected_kinds: &[String],
) -> Result<()> {
    if next <= at {
        return Ok(());
    }
    let Some(_lock) = SubscriberLock::try_take(&center.dir, name)? else {
        return Ok(());
    };
    advance_unmatched_held(center, name, at, next, expected_kinds, false)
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
    Ok(!fetch_events(center, min_at, 1, &[])?.events.is_empty())
}

fn filtered_subscriber_due(center: &Center, name: &str, at: i64, kinds: &[String]) -> Result<bool> {
    let batch = fetch_events(center, at, 1, kinds)?;
    if !batch.events.is_empty() {
        return Ok(true);
    }
    advance_unmatched_locked(center, name, at, batch.next, kinds)?;
    Ok(false)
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
    let batch = fetch_events(center, min_at, 1, &union)?;
    if let Some(first) = batch.events.first() {
        let ev_seq = first["seq"].as_i64().unwrap_or(0);
        let ev_kind = first["kind"].as_str().unwrap_or("");
        if filtered
            .iter()
            .any(|(_, at, kinds)| *at < ev_seq && kinds.iter().any(|k| k == ev_kind))
        {
            return Ok(true);
        }
        for (name, at, kinds) in filtered {
            if filtered_subscriber_due(center, name, *at, kinds)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    for (name, at, kinds) in filtered {
        advance_unmatched_locked(center, name, *at, batch.next, kinds)?;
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
    let ready = state::load_ready_cursors(center, names, known_main, main_exact)?;
    let mut unfiltered_min: Option<i64> = None;
    let mut filtered: Vec<(&str, i64, Vec<String>)> = Vec::new();

    let idle: Vec<_> = ready
        .into_iter()
        .filter(|cur| !locks::is_busy(&center.dir, cur.name))
        .collect();
    let mut subscriptions = state::subscriptions(center, idle.iter().map(|cur| cur.name))?;
    for cur in idle {
        let kinds = subscriptions.remove(cur.name).unwrap_or_default();
        if kinds.is_empty() {
            unfiltered_min = Some(unfiltered_min.map_or(cur.at, |m| m.min(cur.at)));
        } else {
            filtered.push((cur.name, cur.at, kinds));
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
    if !state::is_registered(center, name)? {
        return Ok(false);
    }
    let Some(at) = state::ensure_seen(center, name)? else {
        return Ok(false);
    };
    if state::active_failure(center, name, at, false)
        .is_some_and(|f| state::in_backoff(center, &f.value, now()))
    {
        return Ok(false);
    }
    let kinds = state::subscribed_events(center, name)?;
    if kinds.is_empty() {
        unfiltered_events_due(center, at, None, false)
    } else {
        filtered_subscriber_due(center, name, at, &kinds)
    }
}

/// After a command (or request stream line): if any idle subscriber in `names`
/// is owed matching events, start `aigit plugin run` in the background. Busy
/// subscribers are skipped here and recheck after releasing their own locks.
pub(crate) fn kick(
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
    if defer_spawn {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let common = &center.git.common;
    let at = common.to_string_lossy().into_owned();
    let log = center.dir.join("plugin.log");
    let args = ["-C", &at, "plugin", "run", "--background"];
    if let Err(e) = platform::spawn_detached(&exe, &args, common, &log) {
        complain!("aigit: 没能启动送事件的程序：{e}");
    }
}

/// Confirm or record failure after one callback run while holding `<name>`'s lock.
fn settle_batch_result(
    center: &Center,
    name: &str,
    sub: &LockedSubscriber,
    next_seen: i64,
    first_seq: Option<i64>,
    why: Option<String>,
) -> Result<BatchSettle> {
    if !state::subscription_matches(center, name, &sub.kinds)? {
        return Ok(BatchSettle::Stale);
    }
    match why {
        None => {
            platform::failpoint("tell_before_confirm");
            let updated =
                state::advance_seen(center, name, sub.at, next_seen, sub.failed.is_some())?;
            Ok(if updated {
                BatchSettle::Confirmed(next_seen)
            } else {
                BatchSettle::Stale
            })
        }
        Some(why) => {
            let recorded =
                state::record_failure(center, name, sub.at, first_seq, sub.failed.as_ref(), &why)?;
            Ok(if recorded {
                BatchSettle::Failed
            } else {
                BatchSettle::Stale
            })
        }
    }
}

fn prepare_locked_subscriber(
    center: &Center,
    name: &str,
) -> Result<std::result::Result<LockedSubscriber, PassOutcome>> {
    exec::sweep(&center.dir, &locks::scratch_prefix(name), Duration::ZERO);
    center.git.rest();
    if !state::is_registered(center, name)? {
        return Ok(Err(PassOutcome::Recheck(0)));
    }
    let Some(at) = state::ensure_seen(center, name)? else {
        return Ok(Err(PassOutcome::Recheck(0)));
    };
    let failed = state::active_failure(center, name, at, true);
    if failed
        .as_ref()
        .is_some_and(|f| state::in_backoff(center, &f.value, now()))
    {
        return Ok(Err(PassOutcome::Stop(0)));
    }
    let kinds = state::subscribed_events(center, name)?;
    if !kinds.is_empty() {
        let _ = center.main_info(false)?;
    }
    Ok(Ok(LockedSubscriber { at, failed, kinds }))
}

/// Re-verify cursor, registration, and subscription filter right before
/// launching a callback so a subscriber removed, reinstalled, or refiltered
/// after `fetch_events` is never invoked with a stale batch.
fn verify_before_invoke(center: &Center, name: &str, at: i64, kinds: &[String]) -> Result<bool> {
    if state::seen(center, name)? != Some(at) {
        return Ok(false);
    }
    state::subscription_matches(center, name, kinds)
}

/// Deliver all owed batches for one subscriber while holding its exclusive lock.
fn deliver_while_locked(center: &Center, name: &str, lock: &SubscriberLock) -> Result<PassOutcome> {
    let mut sub = match prepare_locked_subscriber(center, name)? {
        Ok(sub) => sub,
        Err(outcome) => return Ok(outcome),
    };
    let limit = center.git.config_secs("aigit.eventTimeout", 60);
    let scratch = exec::scratch(&center.dir, &locks::scratch_name(name))?;
    let mut told = 0usize;

    loop {
        center.git.rest();
        if !state::is_registered(center, name)? || state::seen(center, name)? != Some(sub.at) {
            return Ok(PassOutcome::Recheck(told));
        }
        let cur_kinds = state::subscribed_events(center, name)?;
        if cur_kinds != sub.kinds {
            sub.kinds = cur_kinds;
            if !sub.kinds.is_empty() {
                let _ = center.main_info(false)?;
            }
        }
        let batch = fetch_events(center, sub.at, BATCH, &sub.kinds)?;
        if batch.events.is_empty() {
            advance_unmatched_held(
                center,
                name,
                sub.at,
                batch.next,
                &sub.kinds,
                sub.failed.is_some(),
            )?;
            return Ok(PassOutcome::Recheck(told));
        }
        let first_seq = batch.events.first().and_then(|e| e["seq"].as_i64());
        let last_seq = batch
            .events
            .last()
            .and_then(|e| e["seq"].as_i64())
            .unwrap_or(sub.at);
        let next_seen = batch.next.max(last_seq);
        let input: String = batch.events.iter().map(|e| format!("{e}\n")).collect();
        test_pause("tell");
        if !verify_before_invoke(center, name, sub.at, &sub.kinds)? {
            return Ok(PassOutcome::Recheck(told));
        }

        let lock_env = lock.child_env();
        let (why, said) =
            exec::run_on_event(center, name, lock_env.as_deref(), &scratch, &input, limit)?;
        // Only the last failure is kept with the subscription, and what a
        // subscriber that succeeded had to say is kept nowhere else.
        let shown = exec::shown_name(name, POINT);
        match &why {
            Some(why) => background::note("error", &shown, "subscriber_failed", why),
            None => background::note("warn", &shown, "subscriber_stderr", &said),
        }
        match settle_batch_result(center, name, &sub, next_seen, first_seq, why)? {
            BatchSettle::Confirmed(confirmed) => {
                sub.at = confirmed;
                told += batch.events.len();
                sub.failed = None;
            }
            BatchSettle::Failed => return Ok(PassOutcome::Stop(told)),
            BatchSettle::Stale => return Ok(PassOutcome::Recheck(told)),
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
        match deliver_while_locked(center, name, &lock)? {
            PassOutcome::Stop(n) => {
                total_told += n;
                drop(lock);
                return Ok(total_told);
            }
            PassOutcome::Recheck(n) => {
                total_told += n;
            }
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
pub(crate) fn run(center: &Center) -> Result<Value> {
    let names = exec::names(center, POINT, KEY)?;
    if names.is_empty() {
        return Ok(json!({"running": false, "told": {}}));
    }
    let parent_ctx = platform::LockContext::capture();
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
        let detached: Vec<_> = acquired
            .into_iter()
            .map(|(name, lock)| (name, lock.detach()))
            .collect();
        center.done();
        std::thread::scope(|scope| {
            let handles: Vec<_> = detached
                .into_iter()
                .map(|(name, lock)| {
                    let shown = exec::shown_name(&name, POINT);
                    let parent_ctx = &parent_ctx;
                    let handle = scope.spawn(move || {
                        let _locks = parent_ctx.enter();
                        let lock = lock.attach();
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

pub(crate) fn run_text(r: &Value) -> String {
    let told = r["told"].as_object().into_iter().flatten();
    let told: Vec<_> = told
        .filter_map(|(name, n)| Some((name, n.as_u64().filter(|n| *n > 0)?)))
        .collect();
    let sum: u64 = told.iter().map(|(_, n)| n).sum();
    let each: Vec<_> = told.iter().map(|(name, n)| format!("{name} {n}")).collect();
    let each = match each.is_empty() {
        true => String::new(),
        false => format!("：{}", each.join("、")),
    };
    if r["running"] == true {
        if sum > 0 {
            format!("交出了 {sum} 个事件{each}（另有订阅者正在投递）")
        } else {
            "已经有一个程序在送事件".to_string()
        }
    } else {
        format!("交出了 {sum} 个事件{each}")
    }
}
