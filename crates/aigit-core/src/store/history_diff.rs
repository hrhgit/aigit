//! State-diff event emission and change reopening split from `history.rs`.

use super::db::{event, row};
use super::landings::{self, LiveSpell};
use crate::error::Result;
use rusqlite::Connection;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) type LiveMap = BTreeMap<(String, String), LiveSpell>;

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_state_diff(
    db: &Connection,
    before_live: &LiveMap,
    before_change_live: &HashSet<String>,
    after_live: &LiveMap,
    land_entries: &HashMap<(String, String), i64>,
    rev_entries: &HashMap<String, i64>,
    new_main: &str,
    final_step: i64,
) -> Result<()> {
    let mut rev_items = Vec::new();
    let mut lost_changes = BTreeSet::new();
    for ((ch, ver), before_sp) in before_live {
        if after_live.contains_key(&(ch.clone(), ver.clone())) {
            continue;
        }
        let (rev_main, rev_step) =
            lookup_reverting_commit(db, &before_sp.main_commit, new_main, final_step)?;
        lost_changes.insert(ch.clone());
        rev_items.push((
            rev_step,
            before_sp.step_no,
            before_sp.batch_ord,
            ch,
            ver,
            before_sp,
            rev_main,
        ));
    }
    rev_items.sort_by(|a, b| (a.0, a.1, a.2, a.3, a.4).cmp(&(b.0, b.1, b.2, b.3, b.4)));

    let mut reopened_changes = HashSet::new();
    for ch in &lost_changes {
        if before_change_live.contains(ch) && !landings::change_has_live_landing(db, ch)? {
            // Keep `close_reason='landed'` to preserve `formal/queue-v3-golden.jsonl`
            // Scenario #18 (`closed_change_refused`) and `Kernel.lean:75-84`.
            let reopened = db.execute(
                "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
                 WHERE id=?1 AND state='closed' AND close_reason='landed'",
                [ch],
            )? > 0;
            if reopened {
                reopened_changes.insert(ch.clone());
            }
        }
    }

    for (_, _, _, ch, ver, before_sp, rev_main) in rev_items {
        let reopened = reopened_changes.remove(ch);
        let entry = rev_entries.get(&rev_main).copied();
        let who = match &before_sp.who {
            Some(w) => Some(w.clone()),
            None => crate::names::change_who(db, ch)?,
        };
        let data = json!({
            "entry": entry,
            "landing": before_sp.main_commit,
            "version": ver,
            "main": rev_main,
            "reopened": reopened,
            "who": who.map(|w| w.to_json()),
        });
        event(db, "reverted", Some(ch), data)?;
    }

    let mut land_items = Vec::new();
    for ((ch, ver), after_sp) in after_live {
        if before_live.contains_key(&(ch.clone(), ver.clone())) {
            continue;
        }
        land_items.push((after_sp.step_no, after_sp.batch_ord, ch, ver, after_sp));
    }
    land_items.sort_by(|a, b| (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3)));

    for (_, _, ch, ver, after_sp) in land_items {
        let entry = land_entries.get(&(ch.clone(), ver.clone())).copied();
        let mut data = json!({
            "entry": entry,
            "version": ver,
            "main": after_sp.main_commit,
        });
        if let Some(who) = &after_sp.who {
            data["who"] = who.to_json();
        }
        event(db, "landed", Some(ch), data)?;
    }
    Ok(())
}

fn lookup_reverting_commit(
    db: &Connection,
    landing: &str,
    new_main: &str,
    final_step: i64,
) -> Result<(String, i64)> {
    type Row = (Option<String>, Option<i64>, Option<String>, Option<i64>);
    let sql = "SELECT spell_reverted_by, spell_reverted_step, reverted_by, reverted_step
               FROM trunk_landings WHERE main_commit=?1";
    if let Some((sr, srs, cr, crs)) = row::<Row>(db, sql, [landing])? {
        if let Some(rev) = sr {
            return Ok((rev, srs.unwrap_or(final_step)));
        }
        if let Some(rev) = cr {
            return Ok((rev, crs.unwrap_or(final_step)));
        }
    }
    Ok((new_main.to_string(), final_step))
}
