//! Queue records, with an ordered active set and exact reverse lookups for
//! candidates and requested work. Queue transitions run under queue.lock.
use super::Selection;
use super::candidate::Entry;
use super::{
    ActiveKeys, ActiveLand, End, EndFields, EntryFields, Kind, LandMatch, NewEntry, TerminalRow,
    format_entry,
};
use crate::error::Result;
use crate::names::Who;
use crate::store::landings::LiveLanding;
use crate::store::native::{Index, Key, Version, increment};
use crate::store::{Connection, Store, now, parsed};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};

fn get(db: &Connection, id: i64) -> Result<Option<EntryFields>> {
    Index::Queue.number(id).get(db)
}

fn request_key(request: LandMatch<'_>) -> Key {
    match request {
        LandMatch::Land { change, version } => Index::Land.text(change).text(version),
        LandMatch::Revert { landing } => Index::Revert.text(landing),
        LandMatch::Rollback { target, upto } => Index::Rollback.text(target).text(upto),
    }
}

pub(super) fn insert(db: &Connection, entry: NewEntry<'_>) -> Result<i64> {
    let id = increment(db, "queue", 1)?;
    let (kind, reverts, to, upto) = match entry.request {
        LandMatch::Land { .. } => (Kind::Land, None, None, None),
        LandMatch::Revert { landing } => (Kind::Revert, Some(landing.to_owned()), None, None),
        LandMatch::Rollback { target, upto } => (
            Kind::Rollback,
            None,
            Some(target.to_owned()),
            Some(upto.to_owned()),
        ),
    };
    let fields = EntryFields {
        entry: Some(id),
        kind: kind.as_str().to_string(),
        change_id: entry.change.to_string(),
        version: entry.version.to_string(),
        message: entry.message.to_string(),
        files: entry.files,
        enqueued: now(),
        reverts,
        to,
        upto,
        who: entry
            .who
            .map(|s| parsed(s.to_owned()))
            .unwrap_or(Value::Null),
        outcome: None,
        reason: String::new(),
        detail: Value::Null,
        candidate: None,
        main: None,
        attempts: 0,
        ended: None,
        head: None,
    };
    Index::Queue.number(id).put(db, &fields)?;
    Index::Active.number(id).put(db, &id)?;
    if let LandMatch::Land { change, .. } = entry.request {
        Index::LastLand.text(change).put(db, &id)?;
    } else {
        request_key(entry.request).number(id).put(db, &id)?;
    }
    increment(db, "active", 1)?;
    Ok(id)
}

/// The index and row move together. Clearing an active candidate does not
/// erase the fact that its commit ID was once issued in a candidate event.
fn update_active(
    db: &Connection,
    id: i64,
    apply: impl FnOnce(&mut EntryFields),
) -> Result<Option<Option<String>>> {
    let Some(mut row) = get(db, id)?.filter(|r| r.outcome.is_none()) else {
        return Ok(None);
    };
    let old = row.candidate.clone();
    apply(&mut row);
    if old != row.candidate {
        if let Some(commit) = &old {
            Index::Candidate.text(commit).number(id).delete(db);
        }
        if let Some(commit) = &row.candidate {
            Index::Candidate.text(commit).number(id).put(db, &id)?;
        }
    }
    if row.outcome.is_some() {
        row.ended = Some(now());
        // Replacing a pending version reuses the entry. Index it by version
        // only when it ends, once its version is final.
        if row.kind == "land" {
            Index::Land
                .text(&row.change_id)
                .text(&row.version)
                .number(id)
                .put(db, &id)?;
        }
        Index::Active.number(id).delete(db);
        increment(db, "active", -1)?;
    }
    Index::Queue.number(id).put(db, &row)?;
    Ok(Some(old))
}

pub(super) fn replace(
    db: &Connection,
    id: i64,
    version: &str,
    message: &str,
    files: i64,
) -> Result<()> {
    update_active(db, id, |row| {
        row.version = version.to_owned();
        row.message = message.to_owned();
        row.files = files;
        row.candidate = None;
        row.main = None;
    })?;
    Ok(())
}

pub(super) fn set_candidate(db: &Connection, id: i64, candidate: &str, main: &str) -> Result<()> {
    update_active(db, id, |row| {
        row.candidate = Some(candidate.to_owned());
        row.main = Some(main.to_owned());
        row.attempts += 1;
    })?;
    Ok(())
}

pub(super) fn settle(
    db: &Connection,
    id: i64,
    commit: &str,
    main: Option<&str>,
) -> Result<(bool, Option<String>)> {
    let changed = update_active(db, id, |row| {
        row.candidate = Some(commit.to_owned());
        row.outcome = Some("landed".into());
        if let Some(main) = main {
            row.main = Some(main.to_owned());
        }
    })?;
    Ok((changed.is_some(), changed.flatten()))
}

pub(super) fn end(db: &Connection, id: i64, end: &End<'_>) -> Result<usize> {
    let moved = update_active(db, id, |row| {
        row.outcome = Some(end.outcome.to_owned());
        row.reason = end.reason.to_owned();
        row.detail = end.detail.clone();
        row.candidate = None;
        if let Some(main) = end.main_at {
            row.main = Some(main.to_owned());
        }
    })?;
    Ok(usize::from(moved.is_some()))
}

pub(super) fn end_fields(db: &Connection, id: i64) -> Result<Option<EndFields>> {
    Ok(get(db, id)?
        .filter(|r| r.outcome.is_none())
        .map(|r| (r.kind, r.change_id, r.version, r.candidate)))
}

pub(super) fn cancel_fields(
    db: &Connection,
    id: i64,
) -> Result<Option<(String, String, Option<String>)>> {
    Ok(get(db, id)?.map(|r| (r.kind, r.version, r.outcome)))
}

pub(crate) fn has_active(db: &Connection) -> Result<bool> {
    Index::Active.key().exists(db)
}

pub(super) fn is_active(db: &Connection, id: i64) -> Result<bool> {
    Ok(Index::Active.number(id).get::<i64>(db)?.is_some())
}

fn active_ids(db: &Connection, key: Key) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    for id in key.all::<i64>(db)? {
        if is_active(db, id)? {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(crate) fn active_land_ids(db: &Connection, change: &str) -> Result<Vec<i64>> {
    // Queue order permits one active landing per change. If present, it
    // is the last one, even after any number of in-place replacements.
    if let Some(id) = Index::LastLand.text(change).get(db)?
        && is_active(db, id)?
    {
        return Ok(vec![id]);
    }
    Ok(Vec::new())
}

pub(super) fn candidate_ids(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    active_ids(db, Index::Candidate.text(commit))
}

pub(super) fn candidate_matches(
    db: &Connection,
    commit: &str,
    request: &LandMatch<'_>,
) -> Result<Vec<i64>> {
    let ids = candidate_ids(db, commit)?;
    Ok(ids
        .into_iter()
        .filter(|id| {
            let Ok(Some(row)) = get(db, *id) else {
                return false;
            };
            match request {
                LandMatch::Land { change, version } => {
                    row.kind == "land" && row.change_id == *change && row.version == *version
                }
                LandMatch::Revert { landing } => {
                    row.kind == "revert" && row.reverts.as_deref() == Some(*landing)
                }
                LandMatch::Rollback { target, upto } => {
                    row.kind == "rollback"
                        && row.to.as_deref() == Some(*target)
                        && row.upto.as_deref() == Some(*upto)
                }
            }
        })
        .collect())
}

pub(super) fn issued(db: &Connection, commit: &str, change: Option<&str>) -> Result<bool> {
    Ok(Index::Candidate.text(commit).exists(db)?
        || Index::CandidateEvent
            .text(change.unwrap_or_default())
            .text(commit)
            .exists(db)?)
}

pub(super) fn active_land(db: &Connection, change: &str) -> Result<Vec<ActiveLand>> {
    let mut out = Vec::new();
    for id in active_land_ids(db, change)? {
        let r: EntryFields = Index::Queue.number(id).required(db)?;
        out.push((id, r.version, r.candidate));
    }
    Ok(out)
}

pub(super) fn active_matches(db: &Connection, request: LandMatch<'_>) -> Result<Vec<i64>> {
    if let LandMatch::Land { change, version } = request {
        return Ok(active_land(db, change)?
            .into_iter()
            .filter_map(|(id, v, _)| (v == version).then_some(id))
            .collect());
    }
    active_ids(db, request_key(request))
}

pub(crate) fn active_keys(
    db: &Connection,
    landings: &BTreeMap<String, LiveLanding>,
) -> Result<ActiveKeys> {
    let mut matched = ActiveKeys {
        candidates: HashSet::new(),
        lands: HashSet::new(),
    };
    for (commit, row) in landings {
        if !candidate_ids(db, commit)?.is_empty() {
            matched.candidates.insert(commit.clone());
        }
        if !active_matches(
            db,
            LandMatch::Land {
                change: &row.change_id,
                version: &row.version,
            },
        )?
        .is_empty()
        {
            matched
                .lands
                .insert((row.change_id.clone(), row.version.clone()));
        }
    }
    Ok(matched)
}

pub(crate) fn newer(
    db: &Connection,
    change: &str,
    but: Option<i64>,
    seq: i64,
) -> Result<Option<(i64, String)>> {
    for (id, version, _) in active_land(db, change)?.into_iter().rev() {
        if Some(id) != but && Version::get(db, &version)?.is_some_and(|v| v.seq > seq) {
            return Ok(Some((id, version)));
        }
    }
    Ok(None)
}

pub(super) fn landed_entry_id(
    db: &Connection,
    change: &str,
    main_commit: &str,
) -> Result<Option<i64>> {
    let ids = Index::Candidate
        .text(main_commit)
        .values::<i64>(db, true, usize::MAX)?;
    for id in ids {
        if let Some(r) = get(db, id)?
            && r.kind == "land"
            && r.change_id == change
            && r.outcome.as_deref() == Some("landed")
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub(crate) fn fresh_land(db: &Connection, version: Option<&str>) -> Result<bool> {
    let Some(version) = version else {
        return Ok(true);
    };
    let Some(v) = Version::get(db, version)? else {
        return Ok(true);
    };
    Ok(active_land_ids(db, &v.change)?.is_empty()
        && !Index::Land.text(&v.change).text(version).exists(db)?)
}

pub(super) fn terminal(
    db: &Connection,
    request: LandMatch<'_>,
    main: &str,
) -> Result<Vec<TerminalRow>> {
    let mut out = Vec::new();
    for id in request_key(request).values::<i64>(db, true, usize::MAX)? {
        let row: EntryFields = Index::Queue.number(id).required(db)?;
        if row.main.as_deref() != Some(main) {
            continue;
        }
        let Some(outcome) = row.outcome else { continue };
        if outcome == "noop"
            || (outcome == "rejected" && matches!(row.reason.as_str(), "conflict" | "hook"))
        {
            out.push((id, outcome, row.reason, row.detail.to_string()));
        }
    }
    Ok(out)
}

pub(super) fn head(db: &Connection, version: &str) -> Result<Option<String>> {
    Ok(Version::get(db, version)?.and_then(|v| v.head))
}

fn render(db: &Connection, mut row: EntryFields, required: &[String]) -> Result<Value> {
    row.head = head(db, &row.version)?;
    format_entry(db, row, required)
}

pub(crate) fn entry_json(db: &Connection, id: i64, required: &[String]) -> Result<Option<Value>> {
    db.read(|db| {
        get(db, id)?
            .map(|row| render(db, row, required))
            .transpose()
    })
}

pub(crate) fn last_entry(
    db: &Connection,
    change: &str,
    required: &[String],
) -> Result<Option<Value>> {
    let Some(id) = Index::LastLand.text(change).get(db)? else {
        return Ok(None);
    };
    entry_json(db, id, required)
}

type LastState = (Option<String>, Option<String>, Option<String>);

pub(crate) fn latest_land_state(db: &Connection, change: &str) -> Result<Option<LastState>> {
    let Some(id) = Index::LastLand.text(change).get(db)? else {
        return Ok(None);
    };
    Ok(get(db, id)?.map(|r| (r.outcome, r.candidate, Some(r.version))))
}

pub(super) fn list_entries(db: &Connection, all: bool, required: &[String]) -> Result<Vec<Value>> {
    if all {
        return Index::Queue
            .key()
            .all(db)?
            .into_iter()
            .map(|row| render(db, row, required))
            .collect();
    }
    Index::Active
        .key()
        .all::<i64>(db)?
        .into_iter()
        .map(|id| render(db, Index::Queue.number(id).required(db)?, required))
        .collect()
}

fn targets(db: &Connection, commit: &str) -> Result<BTreeSet<i64>> {
    let mut ids: BTreeSet<_> = candidate_ids(db, commit)?.into_iter().collect();
    if let Some(version) = Version::get(db, commit)? {
        ids.extend(active_matches(
            db,
            LandMatch::Land {
                change: &version.change,
                version: commit,
            },
        )?);
    }
    Ok(ids)
}

type VerdictEntry = (i64, String, String, String, Option<String>);

pub(super) fn verdict_entries(db: &Connection, commit: &str) -> Result<Vec<VerdictEntry>> {
    let mut rows = Vec::new();
    for id in targets(db, commit)? {
        if let Some((kind, change, version, candidate)) = end_fields(db, id)? {
            rows.push((id, kind, change, version, candidate));
        }
    }
    Ok(rows)
}

pub(super) fn entries(store: &Store, selection: Selection<'_>) -> Result<Vec<Entry>> {
    store.read_snapshot(|db| {
        let ids = match selection {
            Selection::Id(id) => vec![id],
            Selection::Active { head_only } => {
                Index::Active
                    .key()
                    .values(db, false, if head_only { 1 } else { usize::MAX })?
            }
            Selection::Target(commit) => targets(db, commit)?.into_iter().collect(),
        };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(r) = get(db, id)? {
                out.push(Entry {
                    id,
                    kind: Kind::parse(&r.kind)?,
                    change: r.change_id,
                    version: r.version,
                    reverts: r.reverts,
                    target: r.to,
                    upto: r.upto,
                    who: Who::from_json(&r.who),
                    message: r.message,
                    files: r.files,
                    candidate: r.candidate,
                    main_at: r.main,
                    verified: None,
                });
            }
        }
        Ok(out)
    })
}

pub(super) fn active_bases(db: &Connection, main: &str) -> Result<Vec<String>> {
    let mut bases = BTreeSet::new();
    for id in Index::Active.key().all::<i64>(db)? {
        if let Some(r) = get(db, id)?
            && r.kind == "land"
            && r.main.as_deref() == Some(main)
            && let Some(v) = Version::get(db, &r.version)?
        {
            bases.insert(v.base);
        }
    }
    Ok(bases.into_iter().collect())
}
