//! Recomputable merge and diff records. Age keys sort by time then by
//! the exact record key, so trimming visits only the oldest records.
use super::{MAX_CACHE_ROWS, Merge, MergeAsk, MergeBatch, RULES, TRIM_STEP};
use crate::error::Result;
use crate::store::native::{Index, Key, increment};
use crate::store::{Connection, Store, meta_get, now};

type Diff = (String, String, String);
type Cached = (String, Vec<String>, i64);

fn merge_key(rules: &str, ask: &MergeAsk) -> Key {
    Index::Merge
        .text(rules)
        .text(&ask.base)
        .text(&ask.ours)
        .text(&ask.theirs)
}

pub(super) fn diff(db: &Connection, a: &str, b: &str) -> Result<Option<Diff>> {
    Index::Diff.text(a).text(b).get(db)
}

pub(super) fn save_diff(db: &Connection, a: &str, b: &str, diff: (&str, &str, &str)) -> Result<()> {
    let key = Index::Diff.text(a).text(b);
    if !key.exists(db)? {
        Index::DiffAge.number(now()).raw(key.bytes()).put(db, &())?;
        key.put(db, &diff)?;
        increment(db, "diffs", 1)?;
    }
    Ok(())
}

pub(super) fn remembered(
    db: &Connection,
    rules: &str,
    ask: &MergeAsk,
) -> Result<Option<(Merge, i64)>> {
    Ok(merge_key(rules, ask)
        .get::<Cached>(db)?
        .map(|(tree, conflicts, time)| (Merge { tree, conflicts }, time)))
}

fn save_merge(db: &Connection, key: Key, merged: Option<&Merge>, ts: i64) -> Result<()> {
    let old = key.get::<Cached>(db)?;
    let (tree, conflicts) = match (merged, &old) {
        (Some(m), Some((tree, conflicts, _))) if m.tree == *tree && m.conflicts == *conflicts => {
            return Ok(());
        }
        (Some(m), _) => (&m.tree, &m.conflicts),
        (None, Some((tree, conflicts, _))) => (tree, conflicts),
        (None, None) => return Ok(()),
    };
    if let Some((_, _, time)) = &old {
        Index::MergeAge.number(*time).raw(key.bytes()).delete(db);
    } else {
        increment(db, "merges", 1)?;
    }
    Index::MergeAge.number(ts).raw(key.bytes()).put(db, &())?;
    key.put(db, &(tree, conflicts, ts))
}

pub(super) fn flush(db: &Connection, batch: &MergeBatch) -> Result<()> {
    let ts = now();
    let rules = meta_get(db, RULES)?;
    for (key, ask, merged) in &batch.pending {
        if rules.as_ref() == Some(key) {
            save_merge(db, merge_key(key, ask), Some(merged), ts)?;
        }
    }
    for (key, ask) in &batch.touched {
        save_merge(db, merge_key(key, ask), None, ts)?;
    }
    Ok(())
}

pub(super) fn rules_changed(db: &Connection, _: &str) -> Result<()> {
    Index::Merge.key().clear(db)?;
    Index::MergeAge.key().clear(db)?;
    Index::Meta.text("merges").delete(db);
    Ok(())
}

fn due(db: &Connection, index: Index, name: &str, old: i64) -> Result<bool> {
    let count: i64 = Index::Meta.text(name).get(db)?.unwrap_or(0);
    if count > MAX_CACHE_ROWS {
        return Ok(true);
    }
    let cutoff = index.number(old);
    Ok(index
        .key()
        .scan(db, false, 1)?
        .first()
        .is_some_and(|(k, _)| k.as_slice() < cutoff.bytes()))
}

pub(super) fn trim(store: &Store, old: i64) -> Result<()> {
    for (index, name) in [(Index::DiffAge, "diffs"), (Index::MergeAge, "merges")] {
        if !due(&store.db, index, name, old)? {
            continue;
        }
        store.write(|db| {
            let count: i64 = Index::Meta.text(name).get(db)?.unwrap_or(0);
            let cutoff = index.number(old);
            let rows = index.key().scan(db, false, (TRIM_STEP * 2) as usize)?;
            let expired = rows
                .iter()
                .take(TRIM_STEP as usize)
                .take_while(|(k, _)| k.as_slice() < cutoff.bytes())
                .count() as i64;
            let remove = expired + (count - expired - MAX_CACHE_ROWS).clamp(0, TRIM_STEP);
            for (key, _) in rows.into_iter().take(remove as usize) {
                db.delete(key[cutoff.bytes().len()..].to_vec());
                db.delete(key);
            }
            increment(db, name, -remove)?;
            Ok(())
        })?;
    }
    Ok(())
}
