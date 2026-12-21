//! Duty 2: find conflicts and tell the authors.
//!
//! Everything here is advice. The check that counts is made again when a
//! candidate is formed in the queue.
mod apply;
mod filter;
mod pairs;
mod records;
mod refresh;
mod shape;

pub(crate) use records::{current_count, of_change, purge};
pub(crate) use refresh::{catch_up, refresh};

use crate::error::Result;
use crate::store::{Connection, event};
use serde_json::json;

/// One event per change involved, so each author's event stream is complete.
pub(super) fn announce(
    db: &Connection,
    kind: &str,
    a: &str,
    b: &str,
    paths: &[String],
) -> Result<()> {
    if b.is_empty() {
        event(db, kind, Some(a), json!({"with": null, "paths": paths}))?;
    } else {
        let who_a = crate::names::change_who(db, a)?.map(|w| w.to_json());
        let who_b = crate::names::change_who(db, b)?.map(|w| w.to_json());
        event(
            db,
            kind,
            Some(a),
            json!({"with": b, "paths": paths, "who": who_a, "with_who": who_b}),
        )?;
        event(
            db,
            kind,
            Some(b),
            json!({"with": a, "paths": paths, "who": who_b, "with_who": who_a}),
        )?;
    }
    Ok(())
}
