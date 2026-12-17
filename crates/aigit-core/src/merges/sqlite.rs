use super::{MAX_CACHE_ROWS, Merge, MergeAsk, MergeBatch, TRIM_STEP};
use crate::error::Result;
use crate::store::{Connection, Store, now, row};
use rusqlite::params;

const INSERT: &str = "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
     WHERE EXISTS (SELECT 1 FROM meta WHERE key='merge_rules' AND value=?1)
     ON CONFLICT(rules, base, ours, theirs) DO UPDATE
       SET tree=excluded.tree, conflicts=excluded.conflicts, time=excluded.time
     WHERE tree<>excluded.tree OR conflicts<>excluded.conflicts";
const TOUCH: &str =
    "UPDATE merges SET time=?5 WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";
const LOOKUP: &str = "SELECT tree, conflicts, time FROM merges
     WHERE rules=?1 AND base=?2 AND ours=?3 AND theirs=?4";

pub(super) fn flush(db: &Connection, batch: &MergeBatch) -> Result<()> {
    let ts = now();
    for (key, ask, merged) in &batch.pending {
        db.prepare_cached(INSERT)?.execute(params![
            key,
            ask.base,
            ask.ours,
            ask.theirs,
            merged.tree,
            serde_json::to_string(&merged.conflicts)?,
            ts
        ])?;
    }
    for (key, ask) in &batch.touched {
        db.prepare_cached(TOUCH)?
            .execute(params![key, ask.base, ask.ours, ask.theirs, ts])?;
    }
    Ok(())
}
pub(super) fn rules_changed(db: &Connection, mark: &str) -> Result<()> {
    db.execute("DELETE FROM merges WHERE rules <> ?1", [mark])?;
    Ok(())
}
pub(super) fn trim(store: &Store, old: i64) -> Result<()> {
    store.write(|db| trim_caches_in(db, old))
}
pub(super) fn remembered(
    db: &Connection,
    key: &str,
    ask: &MergeAsk,
) -> Result<Option<(Merge, i64)>> {
    let found = row::<(String, String, i64)>(db, LOOKUP, [key, &ask.base, &ask.ours, &ask.theirs])?;
    let Some((tree, conflicts, time)) = found else {
        return Ok(None);
    };
    let conflicts = serde_json::from_str(&conflicts)?;
    Ok(Some((Merge { tree, conflicts }, time)))
}

fn trim_caches_in(db: &Connection, old: i64) -> Result<()> {
    for table in ["merges", "diffs"] {
        db.execute(
            &format!(
                "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table}
                 WHERE time < ?1 ORDER BY time ASC LIMIT ?2)"
            ),
            params![old, TRIM_STEP],
        )?;
        let count: i64 =
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        let over = (count - MAX_CACHE_ROWS).max(0);
        if over > 0 {
            db.execute(
                &format!(
                    "DELETE FROM {table} WHERE rowid IN
                     (SELECT rowid FROM {table} ORDER BY time ASC LIMIT ?1)"
                ),
                [over.min(TRIM_STEP)],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SCHEMA;

    fn seed_cache(db: &Connection, fresh: i64, expired: i64, cutoff: i64) {
        for i in 0..expired {
            let t = cutoff - 100 - i;
            db.execute(
                "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                 VALUES('r', ?1, 'o', 't', 'tr', '[]', ?2)",
                params![format!("exp-{i}"), t],
            )
            .unwrap();
            db.execute(
                "INSERT INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, 'b', '[]', '[]', '{}', ?2)",
                params![format!("exp-{i}"), t],
            )
            .unwrap();
        }
        for i in 0..fresh {
            let t = cutoff + 100 + i;
            db.execute(
                "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                 VALUES('r', ?1, 'o', 't', 'tr', '[]', ?2)",
                params![format!("fresh-{i}"), t],
            )
            .unwrap();
            db.execute(
                "INSERT INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, 'b', '[]', '[]', '{}', ?2)",
                params![format!("fresh-{i}"), t],
            )
            .unwrap();
        }
    }

    #[test]
    fn trim_caches_counts_overflow_after_deleting_expired_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let cutoff = 1_000_000i64;
        // 49_500 fresh + 1_000 expired = 50_500 total (> MAX_CACHE_ROWS = 50_000).
        // Deleting the 1_000 expired rows already brings each table to 49_500 <= 50_000,
        // so zero fresh rows may be evicted.
        let tx = db.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS - 500, 1_000, cutoff);
        tx.commit().unwrap();

        let tx = db.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                remain,
                MAX_CACHE_ROWS - 500,
                "{table} must keep all fresh rows when deleting expired brings count under cap"
            );
        }

        // 50_300 fresh + 200 expired: delete 200 expired, then 300 oldest fresh -> MAX_CACHE_ROWS.
        let db2 = Connection::open_in_memory().unwrap();
        db2.execute_batch(SCHEMA).unwrap();
        let tx = db2.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS + 300, 200, cutoff);
        tx.commit().unwrap();

        let tx = db2.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db2
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(remain, MAX_CACHE_ROWS, "{table} must trim down to cap");
        }

        // 52_001 fresh + 5 expired: step 1 deletes 5 expired, step 2 deletes TRIM_STEP (2_000)
        // of the 2_001 overflow -> MAX_CACHE_ROWS + 1.
        let db3 = Connection::open_in_memory().unwrap();
        db3.execute_batch(SCHEMA).unwrap();
        let tx = db3.unchecked_transaction().unwrap();
        seed_cache(&tx, MAX_CACHE_ROWS + TRIM_STEP + 1, 5, cutoff);
        tx.commit().unwrap();

        let tx = db3.unchecked_transaction().unwrap();
        trim_caches_in(&tx, cutoff).unwrap();
        tx.commit().unwrap();

        for table in ["merges", "diffs"] {
            let remain: i64 = db3
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                remain,
                MAX_CACHE_ROWS + 1,
                "{table} must apply TRIM_STEP independently to post-expiry overflow"
            );
        }
    }
}
