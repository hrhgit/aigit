//! State-diff event emission and change reopening split from `history.rs`.
//!
//! Events are computed per landing commit: newly live known commits emit
//! `landed`, and previously live known commits that became non-live emit
//! `reverted`, interleaved in trunk `(step, ord)` order. Any `closed(landed)`
//! change losing ANY live landing commit (known or pending) is reopened.
use super::landings::{self, LiveLanding};
use crate::error::Result;
use crate::store::Connection;
use crate::store::event;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) type LiveMap = BTreeMap<String, LiveLanding>;

enum DiffEvent<'a> {
    Landed {
        main_commit: &'a str,
        row: &'a LiveLanding,
    },
    Reverted {
        landing: &'a str,
        row: &'a LiveLanding,
        rev_main: String,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_state_diff(
    db: &Connection,
    before_known: &LiveMap,
    before_all: &BTreeMap<String, String>,
    after_known: &LiveMap,
    after_all: &BTreeMap<String, String>,
    land_entries: &HashMap<String, i64>,
    rev_entries: &HashMap<String, i64>,
    new_main: &str,
    final_step: i64,
) -> Result<bool> {
    // Reopen rule (Item 3): any change closed with `close_reason='landed'`
    // reopens whenever ANY of its live landing commits (known OR pending)
    // transitions from live to non-live (revert, rollback, or trunk rewrite).
    let mut lost_changes: BTreeSet<&str> = BTreeSet::new();
    for (mc, ch) in before_all {
        if !after_all.contains_key(mc) {
            lost_changes.insert(ch.as_str());
        }
    }
    for (mc, row) in before_known {
        if !after_known.contains_key(mc) {
            lost_changes.insert(row.change_id.as_str());
        }
    }

    let mut reopened_changes = HashSet::new();
    for ch in lost_changes {
        // Keep `close_reason='landed'` to preserve `formal/queue-v3-golden.jsonl`
        // Scenario #18 (`closed_change_refused`).
        #[cfg(not(feature = "native-store"))]
        let reopened = db.execute(
            "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
             WHERE id=?1 AND state='closed' AND close_reason='landed'",
            [ch],
        )? > 0;
        #[cfg(feature = "native-store")]
        let reopened = if let Some(mut row) = crate::store::native::Change::get(db, ch)? {
            if row.closed.is_some() && row.close_reason.as_deref() == Some("landed") {
                row.closed = None;
                row.close_reason = None;
                row.save(db, row.dir_id.as_deref())?;
                true
            } else {
                false
            }
        } else {
            false
        };
        if reopened {
            reopened_changes.insert(ch.to_string());
        }
    }
    let any_reopened = !reopened_changes.is_empty();

    let events = ordered_events(db, before_known, after_known, new_main, final_step)?;
    let any_event = !events.is_empty();
    for (_, ev) in events {
        match ev {
            DiffEvent::Landed { main_commit, row } => {
                let entry = land_entries.get(main_commit).copied();
                let mut data = json!({
                    "entry": entry,
                    "version": row.version,
                    "main": main_commit,
                });
                if let Some(who) = &row.who {
                    data["who"] = who.to_json();
                }
                event(db, "landed", Some(&row.change_id), data)?;
            }
            DiffEvent::Reverted {
                landing,
                row,
                rev_main,
            } => {
                let reopened = reopened_changes.remove(&row.change_id);
                let entry = rev_entries.get(&rev_main).copied();
                let who = match &row.who {
                    Some(w) => Some(w.clone()),
                    None => crate::names::change_who(db, &row.change_id)?,
                };
                let data = json!({
                    "entry": entry,
                    "landing": landing,
                    "version": row.version,
                    "main": rev_main,
                    "reopened": reopened,
                    "who": who.map(|w| w.to_json()),
                });
                event(db, "reverted", Some(&row.change_id), data)?;
            }
        }
    }
    Ok(any_reopened || any_event)
}

type OrderedEvent<'a> = ((i64, i64, u8, i64, i64, &'a str), DiffEvent<'a>);

fn ordered_events<'a>(
    db: &Connection,
    before_known: &'a LiveMap,
    after_known: &'a LiveMap,
    new_main: &str,
    final_step: i64,
) -> Result<Vec<OrderedEvent<'a>>> {
    // Sort key: (event_step, event_ord, kind_ord, landing_step, landing_ord, main_commit)
    let mut events: Vec<OrderedEvent<'_>> = Vec::new();
    for (mc, after_row) in after_known {
        if !before_known.contains_key(mc) {
            events.push((
                (
                    after_row.step_no,
                    after_row.batch_ord,
                    0,
                    after_row.step_no,
                    after_row.batch_ord,
                    mc.as_str(),
                ),
                DiffEvent::Landed {
                    main_commit: mc.as_str(),
                    row: after_row,
                },
            ));
        }
    }
    for (mc, before_row) in before_known {
        if !after_known.contains_key(mc) {
            // The landing's place comes from the rebuilt trunk when it is
            // still there (M-15).
            let (rev_main, ev_step, ev_ord, at) = match landings::commit_revert_info(db, mc)? {
                Some(info) => (
                    info.reverted_by,
                    info.reverted_step.unwrap_or(final_step),
                    info.reverted_ord.unwrap_or(i64::MAX),
                    (info.step_no, info.batch_ord),
                ),
                None => (
                    new_main.to_string(),
                    final_step,
                    i64::MAX,
                    (before_row.step_no, before_row.batch_ord),
                ),
            };
            events.push((
                (ev_step, ev_ord, 1, at.0, at.1, mc.as_str()),
                DiffEvent::Reverted {
                    landing: mc.as_str(),
                    row: before_row,
                    rev_main,
                },
            ));
        }
    }

    events.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(events)
}
