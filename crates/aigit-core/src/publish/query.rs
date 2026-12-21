//! Shared helpers for reading change metadata, versions, conflicts, and prefix resolution.
use crate::conflict;
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::store::Connection;
use serde_json::{Value, json};

pub(super) struct VersionRow {
    pub(super) json: Value,
    pub(super) base: String,
    pub(super) who: Value,
}

/// The sequence number of the event that opened `change` (`opened`), if it
/// is still kept. A reader that remembers one change's place in the events
/// learns from it which of two changes began first, with no events read.
pub(super) fn opened_seq(db: &Connection, change: &str) -> Result<Option<i64>> {
    crate::store::native::Index::Opened.text(change).get(db)
}

/// What `change` is in conflict with (`conflict::of_change`), each other
/// change with its `opened_seq` (`null` for main).
pub(crate) fn conflicts_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let mut found = conflict::of_change(db, change)?;
    for item in &mut found {
        let other = item["with"].as_str().map(str::to_string);
        item["opened_seq"] = match other {
            Some(other) => json!(opened_seq(db, &other)?),
            None => Value::Null,
        };
    }
    Ok(found)
}

pub(super) fn fallback_who(latest_who: Option<&Value>, name: String) -> Value {
    match latest_who {
        Some(w) => w.clone(),
        None => Who {
            name,
            ..Who::default()
        }
        .to_json(),
    }
}

/// Find a change by its id or a unique prefix of it.
/// Unique match returns the full id; 0 matches returns `not_found`; >1 matches
/// returns `usage` listing the candidate ids in `message` and `data.candidates`.
pub(crate) fn resolve(db: &Connection, prefix: &str) -> Result<String> {
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err("invalid", format!("改动号不合法：{prefix}"));
    }
    let mut ids = super::records::prefixes(db, &prefix.to_ascii_lowercase())?;
    match ids.len() {
        1 => Ok(ids.remove(0)),
        0 => err("not_found", format!("没有改动 {prefix}")),
        _ => {
            let more = ids.len() > 10;
            ids.truncate(10);
            let shown = ids.join("、");
            let suffix = if more { " 等" } else { "" };
            let msg = format!("{prefix} 对应不止一个改动（{shown}{suffix}），请多写几位");
            Err(Error::new("usage", msg).with(json!({"candidates": ids})))
        }
    }
}
