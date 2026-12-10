//! Which work directories are at work on which changes (`changes.attached`).
//! Kept as named kernel methods so the CLI never touches `Store.db` directly.
//!
//! One record says it: `publish` with a `dir` attaches the change to that
//! directory, and closing the change detaches it in the same write. A change
//! a revert opens again after close stays detached until a directory publishes
//! it again. A power cut loses a publish or a close whole, its `attached` with
//! it, so what is read here always agrees with `changes` and `versions`.
use super::Store;
use super::db::{column, rows};
use crate::error::Result;
use serde_json::{Map, Value};

/// A change a work directory on this machine is at work on.
pub struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

/// Reconstruct the `dir` JSON object solely from the origin columns on `changes`
/// (`machine`, `path`, `git_dir`, `dir_id`), omitting absent fields.
pub(crate) fn origin_json(
    machine: Option<String>,
    path: Option<String>,
    git_dir: Option<String>,
    dir_id: Option<String>,
) -> Value {
    if machine.is_none() && path.is_none() && git_dir.is_none() && dir_id.is_none() {
        return Value::Null;
    }
    let mut map = Map::new();
    if let Some(v) = machine {
        map.insert("machine".into(), Value::String(v));
    }
    if let Some(v) = path {
        map.insert("path".into(), Value::String(v));
    }
    if let Some(v) = git_dir {
        map.insert("git_dir".into(), Value::String(v));
    }
    if let Some(v) = dir_id {
        map.insert("id".into(), Value::String(v));
    }
    Value::Object(map)
}

impl Store {
    /// The changes the work directories on this machine are at work on, but for
    /// those with a landing on its way (that landing says how they end).
    pub fn attached_on(&self) -> Result<Vec<LocalOrigin>> {
        let machine = self.machine_id()?;
        let sql = "SELECT c.id, c.git_dir, c.dir_id FROM changes c
             WHERE c.attached=1 AND c.machine=?1 AND c.state='open' AND c.git_dir IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM queue q WHERE q.change_id=c.id
                               AND q.kind='land' AND q.outcome IS NULL)
             ORDER BY c.id";
        Ok(
            rows::<(String, String, Option<String>)>(&self.db, sql, [machine])?
                .into_iter()
                .map(|(change, git_dir, id)| LocalOrigin {
                    change,
                    git_dir,
                    id,
                })
                .collect(),
        )
    }

    /// The open changes the work directory with `dir_id` on this machine is at work on.
    pub fn attached_to(&self, dir_id: &str) -> Result<Vec<String>> {
        let machine = self.machine_id()?;
        let sql = "SELECT id FROM changes
                   WHERE attached=1 AND machine=?1 AND dir_id=?2 AND state='open' LIMIT 2";
        column(&self.db, sql, [machine.as_str(), dir_id])
    }
}
