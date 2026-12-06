//! What plugins say about commits on main, shown by `status`.
//!
//! A plugin that looks at main after a landing (runs the slow tests, say)
//! writes what it found as a git note on that commit, all of them under one
//! notes ref: `git notes --ref=aigit append -m "..." <commit>`. The kernel
//! does not read them. `status` shows the newest one on main.
use aigit_core::Store;
use aigit_core::error::Result;
use aigit_core::store::MAIN;
use serde_json::{Value, json};

pub const NOTES: &str = "refs/notes/aigit";

/// How far back along main a note is looked for.
const LOOK_BACK: usize = 50;

/// The newest note on main's first-parent line, within its last `LOOK_BACK`
/// commits: on which commit, how many commits main has gone past it, and
/// what it says. `null` when there is none. With no notes at all this is
/// one look at a ref, which the git library answers without starting a git.
pub fn on_main(store: &Store) -> Result<Value> {
    if !store.git.has_ref(NOTES)? {
        return Ok(Value::Null);
    }
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(Value::Null);
    };
    let said = store.git.run(&[
        "log",
        "--first-parent",
        &format!("--max-count={LOOK_BACK}"),
        &format!("--notes={NOTES}"),
        "--format=%H%x1f%N%x1e",
        &main,
    ])?;
    for (behind, record) in said.split('\x1e').enumerate() {
        let Some((commit, note)) = record.trim_start().split_once('\x1f') else {
            continue;
        };
        if !note.trim().is_empty() {
            return Ok(json!({"commit": commit, "behind": behind, "text": note.trim_end()}));
        }
    }
    Ok(Value::Null)
}
