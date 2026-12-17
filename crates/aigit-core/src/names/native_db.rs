use super::Who;
use crate::error::Result;
use crate::store::Connection;
use crate::store::native::{Change, Version};

pub(crate) fn version_who(db: &Connection, sha: &str) -> Result<Option<Who>> {
    Ok(Version::get(db, sha)?.map(|v| v.who))
}

pub(crate) fn change_who(db: &Connection, change: &str) -> Result<Option<Who>> {
    if let Some(v) = Version::latest(db, change)? {
        return Ok(Some(v.who));
    }
    Ok(Change::get(db, change)?.map(|c| Who {
        name: c.name,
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

pub(crate) fn opt_who((name, email, machine, machine_id, agent): OptWhoRow) -> Option<Who> {
    Some(Who {
        name: name?,
        email: email.unwrap_or_default(),
        machine,
        machine_id,
        agent,
    })
}

pub(crate) fn who_or_name(row: OptWhoRow, fallback_name: &str) -> Who {
    opt_who(row).unwrap_or_else(|| Who {
        name: fallback_name.to_owned(),
        ..Who::default()
    })
}

pub(crate) fn landing_who(db: &Connection, landing: &str) -> Result<Option<Who>> {
    crate::store::landings::landing_who(db, landing)
}
