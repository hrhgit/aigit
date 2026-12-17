//! Queries for queue entries and active candidates.
#[path = "sqlite/ops.rs"]
mod ops;
use super::candidate::Entry;
use super::pass::Selection;
use super::{
    ActiveKeys, ActiveLand, EntryFields, Kind, LandMatch, NewEntry, TerminalRow, format_entry,
};
use crate::error::Result;
use crate::names::Who;
use crate::store::{Connection, Store, column, now, one, parsed, row, rows};
pub(super) use ops::*;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::HashSet;
/// Whether there is at least one active (`outcome IS NULL`) queue entry.
pub(crate) fn has_active(db: &Connection) -> Result<bool> {
    let found: i64 = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM queue WHERE outcome IS NULL)")?
        .query_row([], |r| r.get(0))?;
    Ok(found != 0)
}

pub(crate) fn active_keys(
    db: &Connection,
    _: &std::collections::BTreeMap<String, crate::store::landings::LiveLanding>,
) -> Result<ActiveKeys> {
    let mut keys = ActiveKeys {
        candidates: HashSet::new(),
        lands: HashSet::new(),
    };
    let mut stmt = db.prepare_cached(
        "SELECT candidate, kind, change_id, version FROM queue WHERE outcome IS NULL",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (candidate, kind, change, version) = row?;
        keys.candidates.extend(candidate);
        if kind == "land" {
            keys.lands.insert((change, version));
        }
    }
    Ok(keys)
}

const ENTRY_SELECT: &str =
    "SELECT q.id, q.kind, q.change_id, q.version, q.reverts, q.target, q.upto,
            q.who, q.message, q.files, q.enqueued, q.candidate, q.main_at,
            q.attempts, q.outcome, q.reason, q.detail, q.ended, v.head
     FROM queue q
     LEFT JOIN versions v ON v.commit_sha=q.version";

type RawEntryRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
);

fn decode_entry(db: &Connection, raw: RawEntryRow, required: &[String]) -> Result<Value> {
    let (
        id,
        kind,
        change_id,
        version,
        reverts,
        target,
        upto,
        who,
        message,
        files,
        enqueued,
        candidate,
        main_at,
        attempts,
        outcome,
        reason,
        detail,
        ended,
        head,
    ) = raw;
    format_entry(
        db,
        EntryFields {
            entry: Some(id),
            kind,
            change_id,
            version,
            message,
            outcome,
            reason,
            detail: parsed(detail),
            candidate,
            main: main_at,
            attempts,
            enqueued,
            ended,
            reverts,
            to: target,
            upto,
            files,
            head,
            who: who.map(parsed).unwrap_or(Value::Null),
        },
        required,
    )
}

fn read_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEntryRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
        r.get(15)?,
        r.get(16)?,
        r.get(17)?,
        r.get(18)?,
    ))
}

/// Format one queue entry as JSON (`op: "queue"` item).
pub(crate) fn entry_json(db: &Connection, id: i64, required: &[String]) -> Result<Option<Value>> {
    let sql = format!("{ENTRY_SELECT} WHERE q.id=?1");
    let raw = db
        .prepare_cached(&sql)?
        .query_row([id], read_raw)
        .optional()?;
    raw.map(|r| decode_entry(db, r, required)).transpose()
}

/// The change's latest `land` queue entry (if any), formatted for `changes` `with: ["queue"]`.
pub(crate) fn last_entry(
    db: &Connection,
    change: &str,
    required: &[String],
) -> Result<Option<Value>> {
    let sql =
        format!("{ENTRY_SELECT} WHERE q.change_id=?1 AND q.kind='land' ORDER BY q.id DESC LIMIT 1");
    let raw = db
        .prepare_cached(&sql)?
        .query_row([change], read_raw)
        .optional()?;
    raw.map(|r| decode_entry(db, r, required)).transpose()
}

pub(super) fn list_entries(db: &Connection, all: bool, required: &[String]) -> Result<Vec<Value>> {
    let filter = if all { "" } else { "WHERE q.outcome IS NULL" };
    let sql = format!("{ENTRY_SELECT} {filter} ORDER BY q.id");
    let raw_list: Vec<RawEntryRow> = db
        .prepare_cached(&sql)?
        .query_map([], read_raw)?
        .collect::<rusqlite::Result<_>>()?;
    let mut entries = Vec::with_capacity(raw_list.len());
    for raw in raw_list {
        entries.push(decode_entry(db, raw, required)?);
    }
    Ok(entries)
}

pub(crate) fn fresh_land(db: &Connection, version: Option<&str>) -> Result<bool> {
    let sql = "SELECT NOT EXISTS(
        SELECT 1 FROM queue WHERE kind='land'
        AND change_id=(SELECT change_id FROM versions WHERE commit_sha=?1)
        AND (outcome IS NULL OR version=?1))";
    Ok(db
        .prepare_cached(sql)?
        .query_row([version], |row| row.get(0))?)
}

type RawRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    Option<String>,
    Option<String>,
);

pub(super) fn entries(store: &Store, selection: Selection<'_>) -> Result<Vec<Entry>> {
    let read = |filter: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<RawRow>> {
        let sql = format!(
            "SELECT id, kind, change_id, version, reverts, target, upto, who,
                      message, files, candidate, main_at
               FROM queue WHERE {filter} ORDER BY id"
        );
        rows(&store.db, &sql, args)
    };
    let raw: Vec<RawRow> = match selection {
        Selection::Id(id) => read("id=?1", &[&id])?,
        Selection::Target(commit) => read(
            "outcome IS NULL AND (candidate=?1 OR (kind='land' AND version=?1))",
            &[&commit],
        )?,
        Selection::Active { head_only: true } => read(
            "id=(SELECT id FROM queue WHERE outcome IS NULL ORDER BY id LIMIT 1)",
            &[],
        )?,
        Selection::Active { head_only: false } => read("outcome IS NULL", &[])?,
    };
    let mut out = Vec::with_capacity(raw.len());
    for (id, kind, change, version, reverts, target, upto, who, message, files, cand, main_at) in
        raw
    {
        out.push(Entry {
            id,
            kind: Kind::parse(&kind)?,
            change,
            version,
            reverts,
            target,
            upto,
            who: who.and_then(|s| Who::from_json(&parsed(s))),
            message,
            files,
            candidate: cand,
            verified: None,
            main_at,
        });
    }
    Ok(out)
}

pub(super) fn active_bases(db: &Connection, main: &str) -> Result<Vec<String>> {
    column(
        db,
        "SELECT DISTINCT v.base FROM queue q JOIN versions v ON v.commit_sha=q.version
             WHERE q.outcome IS NULL AND q.kind='land' AND q.main_at=?1",
        [main],
    )
}

pub(super) fn is_active(db: &Connection, id: i64) -> Result<bool> {
    Ok(one::<i64>(
        db,
        "SELECT 1 FROM queue WHERE id=?1 AND outcome IS NULL",
        [id],
    )?
    .is_some())
}

pub(super) fn set_candidate(
    db: &Connection,
    id: i64,
    candidate: &str,
    cur_main: &str,
) -> Result<()> {
    db.execute(
        "UPDATE queue SET candidate=?2, main_at=?3, attempts=attempts+1
                     WHERE id=?1 AND outcome IS NULL",
        params![id, candidate, cur_main],
    )?;
    Ok(())
}
pub(super) fn end_fields(db: &Connection, id: i64) -> Result<Option<super::EndFields>> {
    row::<(String, String, String, Option<String>)>(
        db,
        "SELECT kind, change_id, version, candidate FROM queue WHERE id=?1 AND outcome IS NULL",
        [id],
    )
}

pub(super) fn end(db: &Connection, id: i64, end: &super::End<'_>) -> Result<usize> {
    let detail_text = end.detail.to_string();
    let moved = db.execute(
        "UPDATE queue
         SET outcome=?2, reason=?3, detail=?4, candidate=NULL,
             main_at=COALESCE(?5, main_at), ended=?6
         WHERE id=?1 AND outcome IS NULL",
        params![id, end.outcome, end.reason, detail_text, end.main_at, now()],
    )?;
    Ok(moved)
}

pub(super) fn candidate_ids(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    let made = column::<i64>(
        db,
        "SELECT id FROM queue WHERE candidate=?1 AND outcome IS NULL ORDER BY id",
        [commit],
    )?;
    Ok(made)
}

pub(super) fn active_matches(db: &Connection, peer: LandMatch<'_>) -> Result<Vec<i64>> {
    let asked = match peer {
        LandMatch::Land { change, version } => column::<i64>(
            db,
            "SELECT id FROM queue
             WHERE change_id=?1 AND version=?2 AND kind='land' AND outcome IS NULL
             ORDER BY id",
            [change, version],
        )?,
        LandMatch::Revert { landing } => column::<i64>(
            db,
            "SELECT id FROM queue WHERE kind='revert' AND reverts=?1 AND outcome IS NULL ORDER BY id",
            [landing],
        )?,
        LandMatch::Rollback { target, upto } => column::<i64>(
            db,
            "SELECT id FROM queue
             WHERE kind='rollback' AND target=?1 AND upto=?2 AND outcome IS NULL
             ORDER BY id",
            [target, upto],
        )?,
    };
    Ok(asked)
}

pub(super) fn settle(
    db: &Connection,
    id: i64,
    landed_commit: &str,
    prev_main: Option<&str>,
) -> Result<(bool, Option<String>)> {
    let old_cand: Option<String> =
        one::<Option<String>>(db, "SELECT candidate FROM queue WHERE id=?1", [id])?.flatten();
    let moved = db.execute(
        "UPDATE queue
         SET outcome='landed', reason='', detail='null',
             candidate=?2, main_at=COALESCE(?3, main_at), ended=?4
         WHERE id=?1 AND outcome IS NULL",
        params![id, landed_commit, prev_main, now()],
    )? > 0;
    Ok((moved, old_cand))
}
