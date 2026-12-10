//! Reconstructing the `dir` JSON object from origin columns on `changes`
//! (`machine`, `path`, `git_dir`, `dir_id`, `attached`).
//!
//! One record says it: `publish` with a `dir` attaches the change to that
//! directory, and closing the change detaches it in the same write. A change
//! a revert opens again after close stays detached until a directory publishes
//! it again. A power cut loses a publish or a close whole, its `attached` with
//! it, so what is read here always agrees with `changes` and `versions`.
use serde_json::{Map, Value};

/// Reconstruct the `dir` JSON object solely from the origin columns on `changes`
/// (`machine`, `path`, `git_dir`, `dir_id`, `attached`), omitting absent fields.
pub(crate) fn origin_json(
    machine: Option<String>,
    path: Option<String>,
    git_dir: Option<String>,
    dir_id: Option<String>,
    attached: bool,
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
    map.insert("attached".into(), Value::Bool(attached));
    Value::Object(map)
}
