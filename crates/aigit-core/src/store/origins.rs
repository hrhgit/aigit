//! Which work directories are at work on which changes (`origins.attached`).
//! Kept as named kernel methods so the CLI never touches `Store.db` directly.
//!
//! One record says it: `publish` with a `dir` attaches the change to that
//! directory, and closing the change detaches it in the same write. A change
//! a revert opens again after close stays detached until a directory publishes
//! it again. A power cut loses a publish or a close whole, its `attached` with
//! it, so what is read here always agrees with `changes` and `versions`.
use super::Store;
use super::db::{one, rows};
use crate::error::Result;
use crate::queue;
use serde_json::{Map, Value};

/// A change a work directory on this machine is at work on.
pub struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

/// Reconstruct the `dir` JSON object solely from the split `origins` columns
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
    /// The changes the work directories on `machine` are at work on, but for
    /// those with a landing on its way (that landing says how they end).
    pub fn attached_on(&self, machine: &str) -> Result<Vec<LocalOrigin>> {
        let sql = format!(
            "SELECT o.change_id, o.git_dir, o.dir_id FROM origins o
             JOIN changes c ON c.id=o.change_id AND c.state='open'
             WHERE o.attached=1 AND o.machine=?1 AND o.git_dir IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM queue q WHERE q.change_id=o.change_id
                               AND q.kind='land' AND q.state IN {})
             ORDER BY o.change_id",
            queue::listed(queue::IN_LINE)
        );
        Ok(
            rows::<(String, String, Option<String>)>(&self.db, &sql, [machine])?
                .into_iter()
                .map(|(change, git_dir, id)| LocalOrigin {
                    change,
                    git_dir,
                    id,
                })
                .collect(),
        )
    }

    /// The open changes the work directory with `dir_id` on `machine` is at work on.
    pub fn attached_to(&self, machine: &str, dir_id: &str) -> Result<Vec<String>> {
        let sql = "SELECT o.change_id FROM origins o
                   JOIN changes c ON c.id=o.change_id AND c.state='open'
                   WHERE o.attached=1 AND o.machine=?1 AND o.dir_id=?2 LIMIT 2";
        Ok(rows::<(String,)>(&self.db, sql, [machine, dir_id])?
            .into_iter()
            .map(|(id,)| id)
            .collect())
    }

    /// Pure-read state (`"open"` / `"closed"` / `None`) of one change.
    pub fn change_state(&self, id: &str) -> Result<Option<String>> {
        one(&self.db, "SELECT state FROM changes WHERE id=?1", [id])
    }
}
