//! Kernel event stream reads (`events`).
use crate::error::Result;
use crate::store::Connection;
use crate::store::{Store, parsed, rows, test_pause};
use rusqlite::params;
use serde_json::{Value, json};

#[cfg(feature = "native-store")]
mod native;
#[cfg(feature = "native-store")]
use native::query_events as native_query_events;

type EventRow = (i64, i64, String, Option<String>, String);

/// Maximum `change_id` bind variables inlined into one `IN (...)` query.
const CHANGE_IDS_CHUNK: usize = 500;

/// Which changes an event query selects.
#[derive(Clone, Copy, Default)]
pub(crate) enum Scope<'a> {
    /// All events (change-scoped and center-level `change_id IS NULL`).
    #[default]
    All,
    /// Events of one change plus center-level (`change_id IS NULL`) events
    /// (`op: "events"` with `change`).
    ChangeAndCenter(&'a str),
    /// Only events belonging to these changes (never `change_id IS NULL`);
    /// an empty slice yields no events (`op: "changes"` with `ids`).
    ChangesOnly(&'a [&'a str]),
}

/// Which kinds of events a read wants: `only` these (all when empty), and
/// not the ones in `skip`. Both are applied in SQL before `limit`.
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

#[cfg(not(feature = "native-store"))]
fn query_events_unfiltered(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    scope: Scope<'_>,
    capped: i64,
) -> Result<Vec<EventRow>> {
    match (upto, scope) {
        (_, Scope::ChangesOnly([])) => Ok(Vec::new()),
        (Some(upto), Scope::ChangeAndCenter(ch)) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 AND seq<=?4 AND (change_id=?2 OR change_id IS NULL)
                 ORDER BY seq LIMIT ?3";
            rows(db, sql, params![since, ch, capped, upto])
        }
        (None, Scope::ChangeAndCenter(ch)) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 AND (change_id=?2 OR change_id IS NULL)
                 ORDER BY seq LIMIT ?3";
            rows(db, sql, params![since, ch, capped])
        }
        (Some(upto), Scope::ChangesOnly([ch])) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE change_id=?2 AND seq>?1 AND seq<=?4
                 ORDER BY seq LIMIT ?3";
            rows(db, sql, params![since, ch, capped, upto])
        }
        (None, Scope::ChangesOnly([ch])) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE change_id=?2 AND seq>?1
                 ORDER BY seq LIMIT ?3";
            rows(db, sql, params![since, ch, capped])
        }
        (upto, Scope::ChangesOnly(ids)) => {
            query_changes_only(db, since, upto, ids, capped, Kinds::default())
        }
        (Some(upto), Scope::All) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 AND seq<=?3
                 ORDER BY seq LIMIT ?2";
            rows(db, sql, params![since, capped, upto])
        }
        (None, Scope::All) => {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 ORDER BY seq LIMIT ?2";
            rows(db, sql, params![since, capped])
        }
    }
}

#[cfg(not(feature = "native-store"))]
fn build_kind_filter<'a>(kinds: Kinds<'a>) -> (String, Vec<&'a str>) {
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
    (filter, rest_skip)
}

#[cfg(not(feature = "native-store"))]
fn query_changes_only(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    ids: &[&str],
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let (filter, rest_skip) = if kinds.any() {
        build_kind_filter(kinds)
    } else {
        (String::new(), Vec::new())
    };
    let upto_clause = if upto.is_some() { " AND seq<=?" } else { "" };
    let run_chunk = |chunk: &[&str]| -> Result<Vec<EventRow>> {
        let change_cond = if chunk.len() == 1 {
            "change_id=?".to_string()
        } else {
            format!("change_id IN ({})", vec!["?"; chunk.len()].join(", "))
        };
        let sql = format!(
            "SELECT seq, time, kind, change_id, data FROM events
             WHERE {change_cond} AND seq>?{upto_clause}{filter}
             ORDER BY seq LIMIT ?"
        );
        let mut vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(chunk.len() + 4 + kinds.only.len() + rest_skip.len());
        for &id in chunk {
            vals.push(id.to_string().into());
        }
        vals.push(since.into());
        if let Some(u) = upto {
            vals.push(u.into());
        }
        for &kind in kinds.only.iter().chain(rest_skip.iter()) {
            vals.push(kind.to_string().into());
        }
        vals.push(capped.into());
        let mut stmt = db.prepare(&sql)?;
        let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| EventRow::try_from(r))?;
        Ok(iter.collect::<rusqlite::Result<_>>()?)
    };
    if ids.len() <= CHANGE_IDS_CHUNK {
        return run_chunk(ids);
    }
    let mut combined = Vec::new();
    for chunk in ids.chunks(CHANGE_IDS_CHUNK) {
        combined.extend(run_chunk(chunk)?);
    }
    combined.sort_by_key(|row| row.0);
    combined.truncate(usize::try_from(capped).unwrap_or(usize::MAX));
    Ok(combined)
}

#[cfg(not(feature = "native-store"))]
fn query_events(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    scope: Scope<'_>,
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    if !kinds.any() {
        return query_events_unfiltered(db, since, upto, scope, capped);
    }
    if let Scope::ChangesOnly(ids) = scope {
        return query_changes_only(db, since, upto, ids, capped, kinds);
    }
    let (filter, rest_skip) = build_kind_filter(kinds);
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
    let (sql, mut vals) = match scope {
        Scope::ChangeAndCenter(ch) => {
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
        Scope::All => {
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?{upto_clause}{filter}
                 ORDER BY seq LIMIT ?"
            );
            let mut vals = Vec::with_capacity(4 + kinds.only.len() + rest_skip.len());
            push_branch(&mut vals, None);
            (sql, vals)
        }
        Scope::ChangesOnly(_) => unreachable!("handled above"),
    };
    vals.push(capped.into());
    let mut stmt = db.prepare(&sql)?;
    let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| EventRow::try_from(r))?;
    Ok(iter.collect::<rusqlite::Result<_>>()?)
}

#[cfg(feature = "native-store")]
fn query_events(
    db: &Connection,
    since: i64,
    upto: Option<i64>,
    scope: Scope<'_>,
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    native_query_events(db, since, upto.unwrap_or(i64::MAX), scope, capped, kinds)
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
/// or omit in SQL before `limit`. `on_disk`: only those already on the disk;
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
    let found = query_events(db, ask.since, Some(upto), ask.scope, capped, ask.kinds)?;
    // Past the events left out (`kinds`), the place jumps only as far as
    // what is already on the disk: a number handed out must be durable, and
    // making other readers' events durable is not this reader's to pay for.
    let max_seq = if ask.kinds.any() && (found.len() as i64) < capped {
        test_pause("events_exclude_after_select");
        #[cfg(feature = "native-store")]
        let max = native::max_seq(db, ask.since, durable)?;
        #[cfg(not(feature = "native-store"))]
        let max = db.query_row(
            "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1 AND seq<=?2",
            params![ask.since, durable],
            |r| r.get::<_, i64>(0),
        )?;
        Some(max)
    } else {
        None
    };
    let mut next = found.last().map_or(ask.since, |row| row.0);
    let list = rows_to_json(found);
    if let Some(max_seq) = max_seq {
        next = next.max(max_seq);
    }
    if ask.on_disk {
        next = next.min(durable);
    }
    Ok(json!({"events": list, "next": next}))
}

/// Events after `since`, in order (`read_in`), read in one snapshot along with
/// whether all events up to `MAX(seq)` were already durable in that snapshot.
pub(crate) fn events(store: &Store, ask: &Ask<'_>) -> Result<(Value, bool)> {
    store.read_snapshot(|db| {
        let (last_event, durable) = Store::event_watermarks_in(db)?;
        let out = read_in(db, durable, ask)?;
        Ok((out, ask.on_disk || last_event <= durable))
    })
}

#[cfg(all(test, not(feature = "native-store")))]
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
        let single_only = plan(
            "SELECT seq, time, kind, change_id, data FROM events
             WHERE change_id='c1' AND seq>0 AND seq<=1000
               AND kind <> 'main_advanced' AND kind NOT IN ('dir_connected')
             ORDER BY seq LIMIT 200",
        );
        assert!(
            single_only.contains("events_change_non_main"),
            "{single_only}"
        );
        assert!(!single_only.contains("TEMP B-TREE"), "{single_only}");
    }
}
