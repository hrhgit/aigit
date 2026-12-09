//! Kernel event stream reads (`last_event`, `events`), and the one read
//! snapshot a reader's answer is taken in (`snapshot`).
use crate::error::Result;
use crate::store::{Store, parsed, rows, test_pause};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

type EventRow = (i64, i64, String, Option<String>, String);

/// The sequence number of the newest event; 0 when there is none. Before it
/// is told to anyone outside, see that it is on the disk (`Store::durable_to`).
pub fn last_event(store: &Store) -> Result<i64> {
    let newest = "SELECT COALESCE(MAX(seq), 0) FROM events";
    Ok(store.db.query_row(newest, [], |r| r.get(0))?)
}

/// Which kinds of events a read wants: `only` these (all when empty), and
/// not the ones in `skip`. Both are applied in SQL before `limit`.
#[derive(Clone, Copy, Default)]
pub struct Kinds<'a> {
    pub only: &'a [&'a str],
    pub skip: &'a [&'a str],
}

impl Kinds<'_> {
    fn any(&self) -> bool {
        !self.only.is_empty() || !self.skip.is_empty()
    }
}

fn query_events(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    change: Option<&str>,
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    if !kinds.any() {
        return match (upto, change) {
            (Some(upto), Some(ch)) => {
                let sql = "SELECT seq, time, kind, change_id, data FROM events
                     WHERE seq>?1 AND seq<=?4 AND (change_id=?2 OR change_id IS NULL)
                     ORDER BY seq LIMIT ?3";
                rows(db, sql, params![since, ch, capped, upto])
            }
            (Some(upto), None) => {
                let sql = "SELECT seq, time, kind, change_id, data FROM events
                     WHERE seq>?1 AND seq<=?3
                     ORDER BY seq LIMIT ?2";
                rows(db, sql, params![since, capped, upto])
            }
            (None, Some(ch)) => {
                let sql = "SELECT seq, time, kind, change_id, data FROM events
                     WHERE seq>?1 AND (change_id=?2 OR change_id IS NULL)
                     ORDER BY seq LIMIT ?3";
                rows(db, sql, params![since, ch, capped])
            }
            (None, None) => {
                let sql = "SELECT seq, time, kind, change_id, data FROM events
                     WHERE seq>?1 ORDER BY seq LIMIT ?2";
                rows(db, sql, params![since, capped])
            }
        };
    }
    let marks = |n: usize| vec!["?"; n].join(", ");
    let mut filter = String::new();
    if !kinds.only.is_empty() {
        filter.push_str(&format!(" AND kind IN ({})", marks(kinds.only.len())));
    }
    if !kinds.skip.is_empty() {
        filter.push_str(&format!(" AND kind NOT IN ({})", marks(kinds.skip.len())));
    }
    let upto_clause = if upto.is_some() { " AND seq<=?" } else { "" };
    let ch_clause = if change.is_some() {
        " AND (change_id=? OR change_id IS NULL)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT seq, time, kind, change_id, data FROM events
         WHERE seq>?{upto_clause}{ch_clause}{filter}
         ORDER BY seq LIMIT ?"
    );
    let mut vals: Vec<rusqlite::types::Value> =
        Vec::with_capacity(4 + kinds.only.len() + kinds.skip.len());
    vals.push(since.into());
    if let Some(upto) = upto {
        vals.push(upto.into());
    }
    if let Some(ch) = change {
        vals.push(ch.to_string().into());
    }
    for &kind in kinds.only.iter().chain(kinds.skip) {
        vals.push(kind.to_string().into());
    }
    vals.push(capped.into());
    let mut stmt = db.prepare(&sql)?;
    let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| EventRow::try_from(r))?;
    Ok(iter.collect::<rusqlite::Result<_>>()?)
}

fn rows_to_json(found: Vec<EventRow>) -> Vec<Value> {
    let mut list = Vec::with_capacity(found.len());
    for (seq, time, kind, change, data) in found {
        let data = parsed(data);
        list.push(json!({"seq": seq, "time": time, "kind": kind, "change": change, "data": data}));
    }
    list
}

/// One read: all of `f` sees the database as it was at one moment (one WAL
/// snapshot), whatever others write meanwhile. Inside a write it is that
/// write's view already.
pub(crate) fn snapshot<T>(store: &Store, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = store
        .db
        .is_autocommit()
        .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
        .transpose()?;
    let db: &Connection = tx.as_deref().unwrap_or(&store.db);
    let value = f(db)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(value)
}

/// What a read of events asks for. With `change`: that change's events plus
/// the ones that concern everybody (main advancing). `kinds`: event kinds to
/// keep or omit in SQL before `limit`. `on_disk`: only those already on the
/// disk; the rest come with a later read.
#[derive(Clone, Copy, Default)]
pub struct Ask<'a> {
    pub since: i64,
    pub change: Option<&'a str>,
    pub limit: i64,
    pub on_disk: bool,
    pub kinds: Kinds<'a>,
}

/// Inside a read snapshot: `{"events": […], "next": …}`. `next` goes past
/// trailing filtered-out rows when fewer than `limit` rows match, so a reader
/// that wants few kinds is not handed the same window again. Nothing is
/// written: the numbers are made durable by whoever hands them out.
pub(crate) fn read_in(store: &Store, db: &Connection, ask: &Ask<'_>) -> Result<Value> {
    let capped = ask.limit.clamp(1, 100_000);
    let durable = store.durable_events()?;
    let upto = match ask.on_disk {
        true => durable,
        false => i64::MAX,
    };
    let found = query_events(db, ask.since, Some(upto), ask.change, capped, ask.kinds)?;
    // Past the events left out (`kinds`), the place jumps only as far as
    // what is already on the disk: a number handed out must be durable, and
    // making other readers' events durable is not this reader's to pay for.
    let max_seq = if ask.kinds.any() && (found.len() as i64) < capped {
        test_pause("events_exclude_after_select");
        Some(db.query_row(
            "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1 AND seq<=?2",
            params![ask.since, durable],
            |r| r.get::<_, i64>(0),
        )?)
    } else {
        None
    };
    let list = rows_to_json(found);
    let mut next = list
        .last()
        .and_then(|e| e["seq"].as_i64())
        .unwrap_or(ask.since);
    if let Some(max_seq) = max_seq {
        next = next.max(max_seq);
    }
    Ok(json!({"events": list, "next": next}))
}

/// Events after `since`, in order (`read_in`), read in one snapshot and on
/// the disk before they are handed out (`Store::durable_to`; nothing waited
/// for with `on_disk`).
pub fn events(store: &Store, ask: &Ask<'_>) -> Result<Value> {
    let read = snapshot(store, |db| read_in(store, db, ask))?;
    let next = read["next"].as_i64().unwrap_or(ask.since);
    if next > ask.since && !ask.on_disk {
        store.durable_to(next)?;
    }
    Ok(read)
}
