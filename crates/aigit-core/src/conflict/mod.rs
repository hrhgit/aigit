//! Duty 2: find conflicts and tell the authors.
//!
//! Everything here is advice. The check that counts is made again when a
//! candidate is formed in the queue.
#[cfg(not(feature = "native-store"))]
mod apply;
mod filter;
#[cfg(feature = "native-store")]
mod native_refresh;
#[cfg(not(feature = "native-store"))]
mod pairs;
#[cfg(not(feature = "native-store"))]
mod refresh;
#[cfg(not(feature = "native-store"))]
mod shape;

#[cfg(feature = "native-store")]
mod native;

#[cfg(feature = "native-store")]
pub(crate) use native_refresh::{catch_up, refresh};
#[cfg(not(feature = "native-store"))]
pub(crate) use refresh::{catch_up, refresh};

use crate::error::Result;
use crate::store::Connection;
use crate::store::{event, rows};
use serde_json::{Value, json};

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

/// Drop conflicts that involve a change which is no longer open.
#[cfg(not(feature = "native-store"))]
pub(crate) fn purge(db: &Connection) -> Result<()> {
    let open = "(SELECT id FROM changes WHERE state='open')";
    let sql =
        format!("SELECT a, b FROM conflicts WHERE a NOT IN {open} OR (b<>'' AND b NOT IN {open})");
    for (a, b) in rows::<(String, String)>(db, &sql, [])? {
        db.execute("DELETE FROM conflicts WHERE a=?1 AND b=?2", [&a, &b])?;
        announce(db, "conflict_cleared", &a, &b, &[])?;
    }
    Ok(())
}

/// The same current view for detail and counts. With unfinished work, a
/// new version may have arrived without a matching comparison. A full
/// invalidation (main or rules) retires all rows until the writeback.
#[cfg(not(feature = "native-store"))]
pub(crate) const CURRENT: &str = "(SELECT * FROM conflicts x
    WHERE x.a_version<>'' AND ((SELECT MAX(id) FROM stale) IS NULL OR (
        NOT EXISTS (SELECT 1 FROM stale WHERE change_id='')
        AND x.a_version=(SELECT commit_sha FROM versions WHERE change_id=x.a ORDER BY seq DESC LIMIT 1)
        AND (x.b='' OR x.b_version=(SELECT commit_sha FROM versions WHERE change_id=x.b ORDER BY seq DESC LIMIT 1))
    )))";

/// Current conflicts of one change, for display.
#[cfg(not(feature = "native-store"))]
pub(crate) fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT CASE WHEN x.a=?1 THEN x.b ELSE x.a END, x.paths, x.since,
                      c.title, c.name, v.name, v.email, v.machine, v.machine_id, v.agent
               FROM {CURRENT} x
               LEFT JOIN changes c ON c.id = CASE WHEN x.a=?1 THEN x.b ELSE x.a END
               LEFT JOIN versions v ON v.change_id = c.id
                 AND v.seq = (SELECT MAX(seq) FROM versions WHERE change_id = c.id)
               WHERE x.a=?1 OR x.b=?1
               ORDER BY x.since"
    );
    type Row = (
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut out = vec![];
    for (other, paths, since, title, name, v_name, v_email, v_mach, v_mid, v_agent) in
        rows::<Row>(db, &sql, [change])?
    {
        let paths: Value = serde_json::from_str(&paths)?;
        if other.is_empty() {
            out.push(json!({"with": null, "with_who": null, "paths": paths, "since": since}));
        } else {
            let who = name.as_ref().map(|fallback| {
                crate::names::who_or_name((v_name, v_email, v_mach, v_mid, v_agent), fallback)
            });
            let shown_name = who
                .as_ref()
                .map(|w| w.name.clone())
                .or(name)
                .unwrap_or_default();
            let who_json = who.map(|w| w.to_json());
            // `who` is the other change's author, as it has always been
            // here; `with_who` is the same, under the name events give it.
            out.push(json!({
                "with": other, "title": title.unwrap_or_default(), "name": shown_name,
                "who": who_json.clone(), "with_who": who_json, "paths": paths, "since": since,
            }));
        }
    }
    Ok(out)
}

#[cfg(feature = "native-store")]
pub(crate) use native::{current_count, of_change, purge};
#[cfg(feature = "native-store")]
pub(crate) const CURRENT: &str = "";
