use super::{EventRow, Kinds, Scope};
use crate::error::Result;
use crate::store::Connection;
use crate::store::native::{Index, Key, decode, suffix};
use std::collections::BTreeSet;

pub(super) fn max_seq(_: &Connection, since: i64, durable: i64) -> Result<i64> {
    Ok(since.max(durable))
}

impl Kinds<'_> {
    fn accepts(&self, kind: &str) -> bool {
        (self.only.is_empty() || self.only.contains(&kind)) && !self.skip.contains(&kind)
    }
}

/// Read (since, upto] in bounded chunks. Stop as soon as enough rows match.
/// A sparse filter can skip whole chunks even for a one-event request.
fn visit(
    db: &Connection,
    index: Key,
    mut since: i64,
    upto: i64,
    chunk: usize,
    mut accept: impl FnMut(i64, &[u8]) -> Result<bool>,
) -> Result<()> {
    while since < upto {
        let rows = index.between(db, since, upto, chunk)?;
        let more = rows.len() == chunk;
        for (key, value) in rows {
            since = suffix(&key);
            if !accept(since, &value)? {
                return Ok(());
            }
        }
        if !more {
            break;
        }
    }
    Ok(())
}

/// For scoped or non-main reads, fetch payloads only for the first matching
/// sequences across all selected ranges, in global event order.
pub(super) fn query_events(
    db: &Connection,
    since: i64,
    upto: i64,
    scope: Scope<'_>,
    capped: i64,
    kinds: Kinds<'_>,
) -> Result<Vec<EventRow>> {
    let limit = capped as usize;
    let chunk = if kinds.any() {
        limit.clamp(32, 256)
    } else {
        limit.min(256)
    };
    let include_main = kinds.accepts("main_advanced");
    if matches!(scope, Scope::All) && include_main {
        let mut events = Vec::new();
        visit(db, Index::Event.key(), since, upto, chunk, |_, bytes| {
            let row: EventRow = decode(bytes)?;
            if kinds.accepts(&row.2) {
                events.push(row);
            }
            Ok(events.len() < limit)
        })?;
        return Ok(events);
    }

    let scoped = if include_main {
        Index::EventByChange
    } else {
        Index::NonMainByChange
    };
    let mut selected = BTreeSet::new();
    let mut read = |index: Key| {
        visit(db, index, since, upto, chunk, |seq, bytes| {
            if selected.len() == limit && selected.last().is_some_and(|&last| seq >= last) {
                return Ok(false);
            }
            if kinds.accepts(serde_json::from_slice(bytes)?) {
                selected.insert(seq);
                if selected.len() > limit {
                    selected.pop_last();
                }
            }
            Ok(true)
        })
    };
    match scope {
        Scope::All => read(Index::NonMain.key())?,
        Scope::ChangeAndCenter(id) => {
            read(scoped.text(id))?;
            read(scoped.text(""))?;
        }
        Scope::ChangesOnly(ids) => {
            for id in ids {
                read(scoped.text(id))?;
            }
        }
    }
    selected
        .into_iter()
        .map(|seq| Index::Event.number(seq).required(db))
        .collect()
}
