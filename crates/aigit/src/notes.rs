//! What plugins say about commits on main, shown by `status`.
//!
//! A plugin that looks at main after a landing (runs the slow tests, say)
//! writes what it found as a git note on that commit, all of them under one
//! notes ref: `git notes --ref=aigit append -m "..." <commit>`. The kernel
//! does not read them. `status` shows the newest one on main, and of it what
//! each plugin said last: a plugin that looks again appends what it finds
//! now, and what it said before no longer holds.
use aigit_core::Store;
use aigit_core::error::Result;
use aigit_core::store::MAIN;
use serde_json::{Value, json};
use std::collections::HashSet;

pub const NOTES: &str = "refs/notes/aigit";

/// How far back along main a note is looked for.
const LOOK_BACK: usize = 50;

/// The newest note on main's first-parent line, within its last `LOOK_BACK`
/// commits: on which commit, how many commits `main` (the one the rest of
/// the answer speaks of; main now if not given) has gone past it, and what it
/// says. Each source (`tests:`, `lint:`, …) looks back independently within
/// those `LOOK_BACK` commits so one plugin's note on a newer commit does not
/// hide another plugin's note on an earlier commit. `null` when there is none.
pub fn on_main(store: &Store, main: Option<&str>) -> Result<Value> {
    if !store.git.has_ref(NOTES)? {
        return Ok(Value::Null);
    }
    let main = match main {
        Some(main) => main.to_string(),
        None => match store.git.ref_commit(MAIN)? {
            Some(main) => main,
            None => return Ok(Value::Null),
        },
    };
    // A note may hold any character but NUL: one commit per NUL.
    let said = store.git.run(&[
        "log",
        "-z",
        "--first-parent",
        &format!("--max-count={LOOK_BACK}"),
        &format!("--notes={NOTES}"),
        "--format=%H%n%N",
        &main,
    ])?;
    let mut newest: Option<(&str, usize, &str)> = None;
    let mut seen: HashSet<String> = HashSet::new();
    let mut per_source: Vec<Value> = vec![];
    for (behind, record) in said.split('\0').enumerate() {
        let Some((commit, note)) = record.trim_start().split_once('\n') else {
            continue;
        };
        if note.trim().is_empty() {
            continue;
        }
        let text = note.trim_end();
        if newest.is_none() {
            newest = Some((commit, behind, text));
        }
        for (source, body) in latest_pairs(text) {
            if seen.insert(source.clone()) {
                per_source.push(json!({
                    "source": source,
                    "text": body,
                    "commit": commit,
                    "behind": behind,
                }));
            }
        }
    }
    let Some((commit, behind, text)) = newest else {
        return Ok(Value::Null);
    };
    Ok(json!({"commit": commit, "behind": behind, "text": text, "latest": per_source}))
}

fn latest_pairs(note: &str) -> Vec<(String, String)> {
    let mut said: Vec<(String, String)> = vec![];
    for paragraph in note.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        let first = paragraph.lines().next().unwrap_or("");
        let source = first
            .split_once(':')
            .or_else(|| first.split_once('：'))
            .map(|(who, _)| who.trim().to_string())
            .unwrap_or_default();
        said.retain(|(who, _)| *who != source);
        said.push((source, paragraph.to_string()));
    }
    said
}

#[cfg(test)]
fn latest(note: &str) -> Vec<Value> {
    latest_pairs(note)
        .into_iter()
        .map(|(source, text)| json!({"source": source, "text": text}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::latest;

    #[test]
    fn each_says_what_it_said_last() {
        let note = "tests: fail\n- all：失败\n\nlint: ok\n\ntests: pass\n";
        let got = latest(note);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0]["source"], "lint");
        assert_eq!(got[1]["text"], "tests: pass");
        assert_eq!(latest("hello")[0]["source"], "");
    }
}
