use super::{EventRow, Kinds, Scope};
use crate::error::Result;
use crate::store::{Connection, rows};
use rusqlite::params;

/// Maximum `change_id` bind variables inlined into one `IN (...)` query.
const CHANGE_IDS_CHUNK: usize = 500;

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

pub(super) fn query_events(
    db: &Connection,
    since: i64,
    upto: i64,
    scope: Scope<'_>,
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    let upto = Some(upto);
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

pub(super) fn max_seq(db: &Connection, since: i64, durable: i64) -> Result<i64> {
    Ok(db.query_row(
        "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1 AND seq<=?2",
        params![since, durable],
        |r| r.get(0),
    )?)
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
