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

fn query_events_unfiltered(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    change: Option<&str>,
    capped: i64,
) -> Result<Vec<EventRow>> {
    match (upto, change) {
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
        return query_events_unfiltered(db, since, upto, change, capped);
    }
    let marks = |n: usize| vec!["?"; n].join(", ");
    // SQLite matches the partial indexes `events_non_main` and
    // `events_change_non_main` only when `kind <> 'main_advanced'` appears as
    // a literal conjunct in WHERE (not behind a bound `NOT IN (?)` parameter).
    let skip_main = kinds.skip.contains(&"main_advanced")
        || (!kinds.only.is_empty() && !kinds.only.contains(&"main_advanced"));
    let rest_skip: Vec<&str> = kinds
        .skip
        .iter()
        .copied()
        .filter(|&k| !skip_main || k != "main_advanced")
        .collect();
    let mut filter = String::new();
    if skip_main {
        filter.push_str(" AND kind <> 'main_advanced'");
    }
    if !kinds.only.is_empty() {
        filter.push_str(&format!(" AND kind IN ({})", marks(kinds.only.len())));
    }
    if !rest_skip.is_empty() {
        filter.push_str(&format!(" AND kind NOT IN ({})", marks(rest_skip.len())));
    }
    let upto_clause = if upto.is_some() { " AND seq<=?" } else { "" };
    let push_branch = |vals: &mut Vec<rusqlite::types::Value>, ch: Option<&str>| {
        if let Some(ch) = ch {
            vals.push(ch.to_string().into());
        }
        vals.push(since.into());
        if let Some(upto) = upto {
            vals.push(upto.into());
        }
        for &kind in kinds.only.iter().chain(rest_skip.iter()) {
            vals.push(kind.to_string().into());
        }
    };
    let (sql, mut vals) = match change {
        Some(ch) => {
            // `UNION ALL` over disjoint `(change_id=? , change_id IS NULL)` lets
            // SQLite do a streaming `MERGE (UNION ALL)` using `events_change_non_main`
            // without a temp B-tree (where `MULTI-INDEX OR` falls back to
            // `events_change_kind` and scans all `main_advanced` rows).
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE change_id=? AND seq>?{upto_clause}{filter}
                 UNION ALL
                 SELECT seq, time, kind, change_id, data FROM events
                 WHERE change_id IS NULL AND seq>?{upto_clause}{filter}
                 ORDER BY seq LIMIT ?"
            );
            let mut vals = Vec::with_capacity(8 + 2 * (kinds.only.len() + rest_skip.len()));
            push_branch(&mut vals, Some(ch));
            push_branch(&mut vals, None);
            (sql, vals)
        }
        None => {
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?{upto_clause}{filter}
                 ORDER BY seq LIMIT ?"
            );
            let mut vals = Vec::with_capacity(4 + kinds.only.len() + rest_skip.len());
            push_branch(&mut vals, None);
            (sql, vals)
        }
    };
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
    if ask.on_disk {
        next = next.min(durable);
    }
    Ok(json!({"events": list, "next": next}))
}

/// Events after `since`, in order (`read_in`), read in one snapshot.
/// Whoever hands returned sequence numbers out ensures they are durable
/// (`request::handle` for JSON requests, `Store::durable_to` for direct callers).
pub fn events(store: &Store, ask: &Ask<'_>) -> Result<Value> {
    snapshot(store, |db| read_in(store, db, ask))
}

/// Scan up to `limit` events after `since` matching `only` in one WAL snapshot.
/// Returns `(matching_events, scanned_to)` where `scanned_to` is the highest
/// sequence number examined in this snapshot (the last matching event when the
/// batch hit `limit`, or the snapshot's `MAX(seq)` when fewer than `limit`
/// matched) so internal cursors such as `event_seen:<plugin>` advance past
/// unmatched events without rescanning.
pub fn scan_kinds(
    store: &Store,
    since: i64,
    limit: i64,
    only: &[&str],
) -> Result<(Vec<Value>, i64)> {
    let capped = limit.clamp(1, 100_000);
    snapshot(store, |db| {
        let kinds = Kinds { only, skip: &[] };
        let found = query_events(db, since, None, None, capped, kinds)?;
        let scanned_to = if (found.len() as i64) < capped {
            db.query_row(
                "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1",
                params![since],
                |r| r.get::<_, i64>(0),
            )?
        } else {
            found.last().map_or(since, |row| row.0)
        };
        let list = rows_to_json(found);
        let next = list
            .last()
            .and_then(|e| e["seq"].as_i64())
            .unwrap_or(since)
            .max(scanned_to);
        Ok((list, next))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_main_advanced_queries_use_partial_indexes() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::store::SCHEMA).unwrap();
        let plan = |sql: &str| -> String {
            let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join(" | ")
        };
        let global = plan(
            "SELECT seq, time, kind, change_id, data FROM events
             WHERE seq>0 AND seq<=1000 AND kind <> 'main_advanced'
             ORDER BY seq LIMIT 200",
        );
        assert!(global.contains("events_non_main"), "{global}");
        let by_change = plan(
            "SELECT seq, time, kind, change_id, data FROM events
             WHERE change_id='c1' AND seq>0 AND seq<=1000
               AND kind <> 'main_advanced' AND kind NOT IN ('dir_connected')
             UNION ALL
             SELECT seq, time, kind, change_id, data FROM events
             WHERE change_id IS NULL AND seq>0 AND seq<=1000
               AND kind <> 'main_advanced' AND kind NOT IN ('dir_connected')
             ORDER BY seq LIMIT 200",
        );
        assert!(by_change.contains("events_change_non_main"), "{by_change}");
        assert!(!by_change.contains("TEMP B-TREE"), "{by_change}");
    }
}
