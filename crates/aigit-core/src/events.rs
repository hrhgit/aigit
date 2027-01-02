//! Kernel event stream reads (`events`).
use crate::error::Result;
use crate::store::Connection;
use crate::store::{MAIN, Store, meta_get, parsed, test_pause};
use aigit_fs::watch::FileWatch;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod query;

type EventRow = (i64, i64, String, Option<String>, String);

/// Which changes an event query selects.
#[derive(Clone, Copy, Default)]
pub(crate) enum Scope<'a> {
    /// All change-scoped and center-wide events.
    #[default]
    All,
    /// Events of one change plus center-wide events
    /// (`op: "events"` with `change`).
    ChangeAndCenter(&'a str),
    /// Only events belonging to these changes;
    /// an empty slice yields no events (`op: "changes"` with `ids`).
    ChangesOnly(&'a [&'a str]),
}

/// Which kinds of events a read wants: `only` these (all when empty), and
/// none of the ones in `skip`. Both filters apply before the limit.
#[derive(Clone, Copy, Default)]
pub(crate) struct Kinds<'a> {
    pub only: &'a [&'a str],
    pub skip: &'a [&'a str],
}

impl Kinds<'_> {
    fn any(&self) -> bool {
        !self.only.is_empty() || !self.skip.is_empty()
    }
}

fn rows_to_json(found: Vec<EventRow>) -> Vec<Value> {
    found
        .into_iter()
        .map(|(seq, time, kind, change, data)| {
            json!({"seq": seq, "time": time, "kind": kind, "change": change, "data": parsed(data)})
        })
        .collect()
}

/// What a read of events asks for. `scope` selects either all events, one
/// change plus center-level events (`op: "events"` with `change`), or strictly
/// a list of changes (`op: "changes"` with `ids`). `kinds`: event kinds to keep
/// or omit before applying `limit`. `on_disk`: only events already on disk;
/// the rest come with a later read.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ask<'a> {
    pub since: i64,
    pub scope: Scope<'a>,
    pub limit: i64,
    pub on_disk: bool,
    pub kinds: Kinds<'a>,
}

/// Inside a read snapshot: `{"events": […], "next": …}`. `next` goes past
/// trailing filtered-out rows when fewer than `limit` rows match, so a reader
/// that wants few kinds is not handed the same window again. Nothing is
/// written: the numbers are made durable by whoever hands them out.
pub(crate) fn read_in(db: &Connection, durable: i64, ask: &Ask<'_>) -> Result<Value> {
    let capped = ask.limit.clamp(1, 100_000);
    let upto = match ask.on_disk {
        true => durable,
        false => i64::MAX,
    };
    let found = query::query_events(db, ask.since, upto, ask.scope, capped, ask.kinds)?;
    let mut next = found.last().map_or(ask.since, |row| row.0);
    // Skip trailing filtered-out events through the durable watermark.
    // This can move the cursor forward without flushing events the reader never saw.
    if ask.kinds.any() && (found.len() as i64) < capped {
        test_pause("events_exclude_after_select");
        next = next.max(ask.since.max(durable));
    }
    let list = rows_to_json(found);
    if ask.on_disk {
        next = next.min(durable);
    }
    Ok(json!({"events": list, "next": next}))
}

/// Events after `since`, in order (`read_in`), read in one snapshot along with
/// whether all visible events were already durable in that snapshot.
fn snapshot(store: &Store, ask: &Ask<'_>) -> Result<(Value, bool)> {
    store.read_snapshot(|db| {
        let (last_event, durable) = Store::event_watermarks_in(db)?;
        let out = read_in(db, durable, ask)?;
        Ok((out, ask.on_disk || last_event <= durable))
    })
}

/// Arm before reading so a write between the read and the wait wakes us.
/// A file notification can precede publication of the mapped end or durable
/// watermark. Keep the CLI's 100 ms recheck even on a quiet descriptor.
pub(crate) fn events(
    store: &Store,
    mut ask: Ask<'_>,
    main: &str,
    wait: Duration,
) -> Result<(Value, bool)> {
    if wait.is_zero() {
        return snapshot(store, &ask);
    }
    let start = Instant::now();
    let path = store.dir.join("state.db");
    let mut watch = FileWatch::open(&path).ok();
    let ref_check = |id: &str| {
        if store.git.has_library() {
            aigit_git::RefCheck::new(&store.git.common, MAIN, id)
        } else {
            None
        }
    };
    let mut reconciled = main.to_owned();
    let mut main_ref = ref_check(&reconciled);
    let mut first = true;
    loop {
        let (reply, durable) = snapshot(store, &ask)?;
        if reply["events"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
            || start.elapsed() >= wait
        {
            return Ok((reply, durable));
        }
        if !durable {
            store.ensure_events_durable()?;
        }
        let next = reply["next"].as_i64().expect("read_in always returns next");
        ask.since = ask.since.max(next);
        // No read lease or Git packs should stay open while sleeping.
        store.done();
        if first {
            test_pause("events_wait");
            first = false;
        }
        loop {
            let pause = wait
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(100));
            match watch.as_ref().map(|file| file.wait(pause)) {
                Some(Ok(true)) => watch = FileWatch::open(&path).ok(),
                Some(Ok(false)) => {}
                _ => {
                    watch = None;
                    std::thread::sleep(pause);
                }
            }
            // A Git ref can move without a center write. Recheck the loose
            // name and, only if absent, the actual packed row on disk.
            let same_ref = main_ref
                .as_mut()
                .is_some_and(aigit_git::RefCheck::unchanged);
            // Another process may have recorded B between two observations
            // of A, even before the A -> B event was flushed to disk.
            let watermark = if same_ref {
                store.read_snapshot(|db| {
                    let same = meta_get(db, "last_main")?.as_deref() == Some(&reconciled);
                    Ok(same.then_some(Store::event_watermarks_in(db)?.1))
                })?
            } else {
                None
            };
            let Some(watermark) = watermark else {
                (reconciled, _) = store.opening_reconcile_unlocked(false)?;
                main_ref = ref_check(&reconciled);
                break;
            };
            // The returned cursor is capped at the prior durable number.
            // If the new watermark equals that cursor it hasn't advanced,
            // even when the caller asked to start further ahead.
            if !ask.on_disk || watermark != next {
                break;
            }
            if start.elapsed() >= wait {
                return Ok((reply, durable));
            }
        }
    }
}
