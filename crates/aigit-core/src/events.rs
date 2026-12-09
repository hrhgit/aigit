//! Kernel event stream reads (`last_event`, `events`, `peek_events`).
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

/// Events after `since`, in order. With `change`: that change's events plus
/// the ones that concern everybody (main advancing). `kinds`: event kinds to
/// keep or omit in SQL before `limit` (advancing `next` past trailing
/// filtered-out rows when fewer than `limit` rows match, so a reader that
/// wants few kinds is not handed the same window again). On the disk before
/// they are handed out (`Store::durable_to`). `on_disk`: only those already
/// on the disk, and nothing is waited for; the rest come with a later read.
pub fn events(
    store: &Store,
    since: i64,
    change: Option<&str>,
    limit: i64,
    on_disk: bool,
    kinds: Kinds<'_>,
) -> Result<Value> {
    let capped = limit.clamp(1, 100_000);
    // Keep both queries (and `durable_events`) on a single WAL read snapshot so
    // concurrent writes cannot push `MAX(seq)` past events query 1 did not see.
    let (found, max_seq) = {
        let tx = store
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&store.db);
        let upto = match on_disk {
            true => store.durable_events()?,
            false => i64::MAX,
        };
        let found = query_events(db, since, Some(upto), change, capped, kinds)?;
        let max_seq = if kinds.any() && (found.len() as i64) < capped {
            test_pause("events_exclude_after_select");
            Some(db.query_row(
                "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1 AND seq<=?2",
                params![since, upto],
                |r| r.get::<_, i64>(0),
            )?)
        } else {
            None
        };
        if let Some(tx) = tx {
            tx.commit()?;
        }
        (found, max_seq)
    };
    let list = rows_to_json(found);
    let mut next = list.last().and_then(|e| e["seq"].as_i64()).unwrap_or(since);
    if let Some(max_seq) = max_seq {
        next = next.max(max_seq);
    }
    if next > since && !on_disk {
        store.durable_to(next)?;
    }
    Ok(json!({"events": list, "next": next}))
}

/// Read visible events for one change after `since` without advancing a global
/// cursor or writing to the database. Used by read-only `aigit status` so it
/// never acquires a SQLite write lock or fsyncs when the directory has no
/// unflushed visible events; returns the newest returned `seq` when it still
/// lies above `events_durable` so the caller can flush it outside directory locks.
pub fn peek_events(
    store: &Store,
    since: i64,
    change: &str,
    limit: i64,
    skip: &[&str],
) -> Result<(Vec<Value>, Option<i64>)> {
    let capped = limit.clamp(1, 100_000);
    let (found, durable) = {
        let tx = store
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&store.db);
        let durable = store.durable_events()?;
        let found = query_events(
            db,
            since,
            None,
            Some(change),
            capped,
            Kinds { only: &[], skip },
        )?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        (found, durable)
    };
    let list = rows_to_json(found);
    let flush_to = list
        .last()
        .and_then(|e| e["seq"].as_i64())
        .filter(|&seq| seq > durable);
    Ok((list, flush_to))
}
