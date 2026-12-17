use crate::error::Result;
use crate::store::Connection;
use serde_json::Value;

pub(crate) struct End<'a> {
    pub outcome: &'static str,
    pub reason: &'a str,
    pub detail: &'a Value,
    pub main_at: Option<&'a str>,
}
pub(crate) enum LandMatch<'a> {
    Land { change: &'a str, version: &'a str },
    Revert { landing: &'a str },
    Rollback { target: &'a str, upto: &'a str },
}
pub(crate) fn end_entry_in(db: &Connection, id: i64, end: End<'_>) -> Result<bool> {
    crate::queue::native::end(db, id, &end).map(|n| n != 0)
}
pub(crate) fn settle_landed(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    peer: LandMatch<'_>,
) -> Result<(Option<i64>, Vec<i64>)> {
    let ids = crate::queue::native::candidate_matches(db, commit, &peer)?;
    for id in &ids {
        crate::queue::native::settle(db, *id, commit, prev_main)?;
    }
    Ok((ids.first().copied(), ids))
}
