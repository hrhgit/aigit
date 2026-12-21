//! Kernel event stream reads (`events`).
use crate::error::Result;
use crate::store::Connection;
use crate::store::{Store, parsed, test_pause};
use serde_json::{Value, json};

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
pub(crate) fn events(store: &Store, ask: &Ask<'_>) -> Result<(Value, bool)> {
    store.read_snapshot(|db| {
        let (last_event, durable) = Store::event_watermarks_in(db)?;
        let out = read_in(db, durable, ask)?;
        Ok((out, ask.on_disk || last_event <= durable))
    })
}
