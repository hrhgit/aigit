//! What `aigit publish --json` and `aigit status --json` say about a work
//! directory, in the few fields the core uses.

use serde_json::Value;

/// One conflict with another open change reported by `aigit status`/`publish`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerConflict {
    pub with: String,
    pub paths: Vec<String>,
    /// The other change's `opened` event sequence number when supplied by the kernel.
    pub opened_seq: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// The directory's open change.
    pub change: Option<String>,
    /// This change's `opened` event sequence number when supplied by the kernel.
    pub change_opened_seq: Option<i64>,
    /// Its newest version: commit, number within the change, tree.
    pub version: Option<String>,
    pub version_seq: i64,
    pub version_tree: Option<String>,
    /// The main commit that version is based on.
    pub version_base: Option<String>,
    /// The version this command recorded; `None` when nothing changed.
    pub published: Option<String>,
    pub base: Option<String>,
    pub main: Option<String>,
    /// The commit HEAD is at (`head`). An older aigit does not say it;
    /// then git is asked (`record::head_of`).
    pub head: Option<String>,
    /// Main was brought into the directory; the main commit it was on before.
    pub caught_up_from: Option<String>,
    /// Files in conflict with main.
    pub main_conflict: Vec<String>,
    /// Conflicts with other open changes: the other change, paths, and `opened_seq`.
    pub peers: Vec<PeerConflict>,
    /// The change's newest landing request: entry, state, version.
    pub queue: Option<(i64, String, String)>,
    /// Unreverted versions of this change already recorded as landed on main.
    pub landed: Vec<String>,
}

/// A string field of a JSON value, when it is one.
fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// The strings of a JSON array; anything else is left out.
pub fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

impl Look {
    pub fn from(value: &Value) -> Look {
        let status = &value["status"];
        let open = status["change"]["state"] == "open";
        let mut look = Look {
            change: open.then(|| text(&status["change"]["id"])).flatten(),
            change_opened_seq: open
                .then(|| status["change"]["opened_seq"].as_i64())
                .flatten(),
            published: text(&value["published"]),
            base: text(&value["base"]),
            main: text(&value["main"]),
            head: text(&value["head"]),
            caught_up_from: text(&value["caught_up_from"]),
            ..Look::default()
        };
        if look.change.is_some() && status["version"].is_object() {
            look.version = text(&status["version"]["commit"]);
            look.version_seq = status["version"]["seq"].as_i64().unwrap_or(0);
            look.version_tree = text(&status["version"]["tree"]);
            look.version_base = text(&status["version"]["base"]);
        }
        for conflict in status["conflicts"].as_array().into_iter().flatten() {
            let paths = strings(&conflict["paths"]);
            match conflict["with"].as_str() {
                None => look.main_conflict.extend(paths),
                Some(with) => look.peers.push(PeerConflict {
                    with: with.to_string(),
                    paths,
                    opened_seq: conflict["opened_seq"].as_i64(),
                }),
            }
        }
        look.main_conflict.sort();
        look.main_conflict.dedup();
        let queue = &status["queue"];
        if let (Some(entry), Some(state)) = (queue["entry"].as_i64(), queue["state"].as_str()) {
            let version = queue["version"].as_str().unwrap_or("").to_string();
            look.queue = Some((entry, state.to_string(), version));
        }
        for item in status["landed"].as_array().into_iter().flatten() {
            if item["reverted"].is_null()
                && let Some(ver) = item["version"].as_str()
                && !ver.is_empty()
            {
                look.landed.push(ver.to_string());
            }
        }
        look
    }
}
