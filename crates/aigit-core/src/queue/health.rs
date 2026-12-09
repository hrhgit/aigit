//! Health of `pre-land` programs computed from their recorded answers
//! (`queue_hook_answers`).
//!
//! No separate alarm state is stored: each program's recent answers live
//! alongside queue records, and `infra_alarms` inspects whether a still-
//! configured `pre-land` program's latest answer was an infrastructure failure
//! (`detail.infra: true`). Any normal answer (`allow`, normal `deny`, or
//! `pending`) clears the streak immediately.
use super::{KEY, POINT};
use crate::error::Result;
use crate::hook::{self, InfraKind};
use crate::store::{Store, now, one, row, rows};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Inside a write: record one `pre-land` program's answer (`by` is `""` for
/// `hooks/pre-land`, or the plugin name). Bounded to at most two rows per
/// program: the first failure in an ongoing failure streak (preserving
/// `first_seen`) and the latest answer.
pub(crate) fn record_answer(
    db: &Connection,
    entry: i64,
    by: &str,
    infra: Option<InfraKind>,
    message: &str,
) -> Result<()> {
    let ts = now();
    let Some(kind) = infra else {
        db.prepare_cached("DELETE FROM queue_hook_answers WHERE by=?1")?
            .execute([by])?;
        db.prepare_cached(
            "INSERT INTO queue_hook_answers(entry, by, infra_kind, message, time)
             VALUES(?1, ?2, NULL, '', ?3)",
        )?
        .execute(params![entry, by, ts])?;
        return Ok(());
    };
    let latest: Option<(i64, Option<String>)> = row(
        db,
        "SELECT id, infra_kind FROM queue_hook_answers WHERE by=?1 ORDER BY id DESC LIMIT 1",
        [by],
    )?;
    if matches!(latest, Some((_, Some(_)))) {
        let earliest: Option<i64> = one(
            db,
            "SELECT id FROM queue_hook_answers
             WHERE by=?1 AND infra_kind IS NOT NULL ORDER BY id ASC LIMIT 1",
            [by],
        )?;
        if let Some(first_id) = earliest {
            db.prepare_cached("DELETE FROM queue_hook_answers WHERE by=?1 AND id<>?2")?
                .execute(params![by, first_id])?;
        }
    } else {
        db.prepare_cached("DELETE FROM queue_hook_answers WHERE by=?1")?
            .execute([by])?;
    }
    db.prepare_cached(
        "INSERT INTO queue_hook_answers(entry, by, infra_kind, message, time)
         VALUES(?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![entry, by, kind.as_str(), message, ts])?;
    Ok(())
}

/// Inside a write: record normal `allow` answers for every program in `allowed`.
pub(crate) fn record_allowed(db: &Connection, entry: i64, allowed: &[String]) -> Result<()> {
    for by in allowed {
        record_answer(db, entry, by, None, "")?;
    }
    Ok(())
}

/// How `by` is shown as a program name (`hooks/pre-land` or `aigit-<name>`).
fn program_name(by: &str) -> String {
    if by.is_empty() {
        format!("hooks/{POINT}")
    } else {
        format!("aigit-{by}")
    }
}

/// Compute center-level alarms for every still-configured `pre-land` program
/// whose latest recorded answer was an infrastructure failure.
pub(crate) fn infra_alarms(store: &Store) -> Result<Vec<Value>> {
    let configured = hook::names(store, POINT, KEY)?;
    if configured.is_empty() {
        return Ok(vec![]);
    }
    let at = now();
    let mut out = vec![];
    for by in configured {
        let items: Vec<(i64, Option<String>, String, i64)> = rows(
            &store.db,
            "SELECT entry, infra_kind, message, time
             FROM queue_hook_answers WHERE by=?1 ORDER BY id",
            [&by],
        )?;
        let Some((entry, Some(kind), message, last_seen)) = items.last() else {
            continue;
        };
        let first_seen = items
            .iter()
            .find(|(_, k, _, _)| k.is_some())
            .map_or(*last_seen, |(_, _, _, t)| *t);
        out.push(json!({
            "alarm": "hook_infra",
            "program": program_name(&by),
            "by": by,
            "infra": true,
            "kind": kind,
            "entry": entry,
            "first_seen": first_seen,
            "last_seen": last_seen,
            "waited": (at - first_seen).max(0),
            "message": message,
        }));
    }
    Ok(out)
}
