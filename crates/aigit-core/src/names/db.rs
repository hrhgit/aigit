//! SQLite lookups for three-part identities (`Who`).
use super::Who;
use crate::error::Result;
use crate::store::{one, row};
use rusqlite::Connection;

type WhoRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn from_row((name, email, machine, machine_id, agent): WhoRow) -> Who {
    Who {
        name,
        email,
        machine,
        machine_id,
        agent,
    }
}

/// The `Who` of one recorded version.
pub(crate) fn version_who(db: &Connection, sha: &str) -> Result<Option<Who>> {
    let sql = "SELECT name, email, machine, machine_id, agent FROM versions WHERE commit_sha=?1";
    Ok(row::<WhoRow>(db, sql, [sha])?.map(from_row))
}

/// The `Who` of a change: its latest version's `Who`, falling back to
/// `changes.name` when no version row is present.
pub(crate) fn change_who(db: &Connection, change: &str) -> Result<Option<Who>> {
    let sql = "SELECT name, email, machine, machine_id, agent FROM versions
               WHERE change_id=?1 ORDER BY seq DESC LIMIT 1";
    if let Some(r) = row::<WhoRow>(db, sql, [change])? {
        return Ok(Some(from_row(r)));
    }
    let name: Option<String> = one(db, "SELECT name FROM changes WHERE id=?1", [change])?;
    Ok(name.map(|name| Who {
        name,
        ..Who::default()
    }))
}

pub(crate) type OptWhoRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Build `Who` from joined optional columns (e.g. `LEFT JOIN versions`),
/// returning `None` when no name is present.
pub(crate) fn opt_who((name, email, machine, machine_id, agent): OptWhoRow) -> Option<Who> {
    Some(Who {
        name: name?,
        email: email.unwrap_or_default(),
        machine,
        machine_id,
        agent,
    })
}

/// Build a change's `Who` from an optional joined latest-version `Who`,
/// falling back to `changes.name` when no version row is present.
pub(crate) fn who_or_name(row: OptWhoRow, fallback_name: &str) -> Who {
    opt_who(row).unwrap_or_else(|| Who {
        name: fallback_name.to_string(),
        ..Who::default()
    })
}

/// The `Who` of a recorded landing (preferring what was read from the landing
/// commit on main, falling back to the version table for pre-migration rows).
///
/// Transitional compat: the `LEFT JOIN versions` / `COALESCE` fallback exists
/// only for `landings` rows written before 2026-12-08 (when `name..agent`
/// columns were added to `landings`). Remove together with `migrate.rs` when
/// `FORMAT` (`store/mod.rs`) is next raised.
pub(crate) fn landing_who(db: &Connection, landing: &str) -> Result<Option<Who>> {
    let sql = "SELECT COALESCE(l.name, v.name), COALESCE(l.email, v.email),
                      COALESCE(l.machine, v.machine), COALESCE(l.machine_id, v.machine_id),
                      COALESCE(l.agent, v.agent)
               FROM landings l LEFT JOIN versions v ON v.commit_sha=l.version
               WHERE l.main_commit=?1";
    Ok(row::<OptWhoRow>(db, sql, [landing])?.and_then(opt_who))
}
