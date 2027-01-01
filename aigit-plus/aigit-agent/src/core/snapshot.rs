//! What `aigit publish --json`, `aigit status --json`, and `aigit dirs --status --json`
//! say about a work directory, in the structured fields the core uses.

use aigit_plugin_kit::fsutil::DirMap;
use serde_json::Value;
use std::path::PathBuf;

/// One catch-up step reported by `aigit` (`caught_up_step_list`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaughtUpStep {
    pub base: String,
    pub main: String,
    pub before_tree: String,
    pub after_tree: String,
}

/// One conflict with another open change reported by `aigit status`/`publish`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerConflict {
    pub with: String,
    pub paths: Vec<String>,
    /// The other change's `opened` event sequence number when supplied by the kernel.
    pub opened_seq: Option<i64>,
}

/// One overdue queue entry reported by `aigit status --json` (`queue_alarms`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueAlarm {
    pub entry: i64,
    pub change: Option<String>,
    pub version: String,
    pub state: String,
    pub waited: i64,
    pub ahead: i64,
    pub by: Option<String>,
    pub message: Option<String>,
}

impl QueueAlarm {
    fn from_value(v: &Value) -> Option<QueueAlarm> {
        if v["alarm"].as_str() == Some("hook_infra") {
            return None;
        }
        let entry = v["entry"].as_i64()?;
        Some(QueueAlarm {
            entry,
            change: text(&v["change"]).filter(|s| !s.is_empty()),
            version: v["version"].as_str().unwrap_or("").to_string(),
            state: v["state"].as_str().unwrap_or("queued").to_string(),
            waited: v["waited"].as_i64().unwrap_or(0),
            ahead: v["ahead"].as_i64().unwrap_or(0),
            by: text(&v["by"]).filter(|s| !s.is_empty() && s != "pre-land"),
            message: text(&v["message"]).filter(|s| !s.is_empty()),
        })
    }
}

/// Kernel queue entry for a change (`status.queue` / `entry_json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueEntry {
    pub entry: i64,
    pub kind: String,
    pub state: String,
    pub version: String,
    pub candidate: Option<String>,
    pub reason_code: String,
    pub main_at: Option<String>,
    pub detail: Value,
    pub head: Option<String>,
    pub updated: u64,
}

impl QueueEntry {
    pub fn from_value(value: &Value) -> Option<QueueEntry> {
        let entry = value["entry"].as_i64()?;
        let state = value["state"].as_str()?.to_string();
        let kind = value["kind"].as_str().unwrap_or("land").to_string();
        let updated = value["updated"]
            .as_u64()
            .or_else(|| value["enqueued"].as_u64())
            .unwrap_or(0);
        Some(QueueEntry {
            entry,
            kind,
            state,
            version: value["version"].as_str().unwrap_or("").to_string(),
            candidate: text(&value["candidate"]),
            reason_code: value["reason"].as_str().unwrap_or("").to_string(),
            main_at: text(&value["main_at"]).or_else(|| text(&value["main"])),
            detail: value.get("detail").cloned().unwrap_or(Value::Null),
            head: text(&value["head"]),
            updated,
        })
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "waiting")
    }

    pub(super) fn is_active_landing(&self) -> bool {
        self.kind == "land" && self.is_active()
    }

    /// Whether this entry was rejected with kernel reason code `"conflict"`.
    pub fn is_conflict(&self) -> bool {
        self.reason_code == "conflict"
    }

    /// Merge refusals and empty results depend on today's *rules*, even
    /// when main has not moved. Only the center can re-evaluate them.
    pub(super) fn needs_recheck(&self, main: Option<&str>) -> bool {
        self.state == "noop"
            || (self.state == "rejected"
                && (self.is_conflict() || main.is_none() || self.rejected_main() != main))
    }

    pub fn is_infra(&self) -> bool {
        self.detail["infra"] == Value::Bool(true)
    }

    pub fn detail_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = strings(&self.detail["paths"])
            .into_iter()
            .filter_map(|p| aigit_plugin_kit::util::normalize_rel_path(&p))
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// Main commit against which this rejection was evaluated: kernel top-level
    /// `main_at` first, falling back to `detail.main` (used by pre-candidate
    /// conflict rejections where `main_at` is null).
    pub fn rejected_main(&self) -> Option<&str> {
        self.main_at
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.detail["main"].as_str().filter(|s| !s.is_empty()))
    }
}

/// Latest unreverted landing recorded by the kernel for a change (`status.last_landed`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastLanded {
    pub version: String,
    pub head: Option<String>,
    pub main: String,
}

impl LastLanded {
    pub fn from_value(value: &Value) -> Option<LastLanded> {
        let version = text(&value["version"]).filter(|s| !s.is_empty())?;
        let main = text(&value["main"])
            .or_else(|| text(&value["main_commit"]))
            .unwrap_or_default();
        Some(LastLanded {
            version,
            head: text(&value["head"]),
            main,
        })
    }
}

/// One reverted landing belonging to this directory, computed by CLI `aigit`
/// (`status --json` and `dirs --status --json`, Req 2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RevertedItem {
    pub author: Option<String>,
    pub reverter: Option<String>,
    pub landing: String,
    pub revert_commit: String,
    pub change: String,
    pub version: String,
    pub title: String,
    pub reason: String,
    pub files: Vec<String>,
}

impl RevertedItem {
    pub fn from_value(v: &Value) -> Option<RevertedItem> {
        let landing = text(&v["landing"]).filter(|s| !s.is_empty())?;
        Some(RevertedItem {
            author: text(&v["landing_agent"]).filter(|s| !s.is_empty()),
            reverter: text(&v["revert_agent"]).filter(|s| !s.is_empty()),
            landing,
            revert_commit: v["revert_commit"].as_str().unwrap_or("").to_string(),
            change: v["change"].as_str().unwrap_or("").to_string(),
            version: v["version"].as_str().unwrap_or("").to_string(),
            title: v["title"].as_str().unwrap_or("").to_string(),
            reason: if v["default_reason"] == true {
                String::new()
            } else {
                text(&v["reason"]).unwrap_or_default()
            },
            files: strings(&v["files"]),
        })
    }

    pub fn from_array(v: &Value) -> Vec<RevertedItem> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::from_value)
            .collect()
    }
}

/// Kernel's current landing view for one workdir's change.
/// Shared by hook refresh (`Snapshot`), turn-end wait, `on-event` (`aigit dirs --status`),
/// and `aigit agent status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LandingView {
    pub change: Option<String>,
    pub version: Option<String>,
    pub main: Option<String>,
    pub base: Option<String>,
    pub last_entry: Option<QueueEntry>,
    pub last_landed: Option<LastLanded>,
    /// Reverted landings for this directory computed by CLI (`reverted`).
    pub reverted: Vec<RevertedItem>,
    pub reverted_total: Option<usize>,
    /// True when the kernel snapshot that produced this view also reported
    /// `status.conflicts` with zero conflicts against main (`with: null`),
    /// and `last_entry` was not mutated locally afterward.
    pub main_conflict_clear: bool,
}

impl LandingView {
    /// Whether this directory currently has an open change whose latest version
    /// has not landed yet.
    pub fn has_unlanded_work(&self) -> bool {
        match (&self.change, &self.version) {
            (Some(_), Some(ver)) => {
                self.last_landed.as_ref().map(|ll| ll.version.as_str()) != Some(ver.as_str())
            }
            _ => false,
        }
    }

    /// Parse one directory object from `aigit dirs --status --json`.
    pub fn from_dir_status(dir_obj: &Value, top_main: Option<&str>) -> LandingView {
        let change = text(&dir_obj["change"]);
        let status = &dir_obj["status"];
        let main = text(&status["main"]).or_else(|| top_main.map(str::to_string));
        let base = text(&dir_obj["base"]);
        let reverted_total = dir_obj["reverted"].as_array().map(|a| {
            dir_obj["reverted_total"]
                .as_u64()
                .map_or(a.len(), |n| n as usize)
        });
        let reverted = RevertedItem::from_array(&dir_obj["reverted"]);
        if change.is_none() || !status.is_object() {
            return LandingView {
                change: None,
                version: None,
                main,
                base,
                last_entry: None,
                last_landed: None,
                reverted_total,
                reverted,
                main_conflict_clear: false,
            };
        }
        let main_conflict_clear = status["conflicts"]
            .as_array()
            .is_some_and(|arr| arr.iter().all(|c| !c["with"].is_null()));
        LandingView {
            change,
            version: text(&status["version"]["commit"]),
            main,
            base,
            last_entry: QueueEntry::from_value(&status["queue"]),
            last_landed: LastLanded::from_value(&status["last_landed"]),
            reverted_total,
            reverted,
            main_conflict_clear,
        }
    }

    /// Parse all directory views from one `aigit dirs --status --json` response.
    pub fn from_dirs_status(resp: &Value) -> (DirMap<LandingView>, Option<String>) {
        let top_main = text(&resp["main"]);
        let map: DirMap<LandingView> = resp["dirs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let dir = PathBuf::from(d["dir"].as_str()?);
                Some((dir, LandingView::from_dir_status(d, top_main.as_deref())))
            })
            .collect();
        (map, top_main)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// Center that produced this workdir snapshot.
    pub machine: Option<String>,
    /// The directory's persistent id when supplied by `aigit publish`/`status`.
    pub dir_id: Option<String>,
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
    /// Whether this snapshot came from a successful `aigit publish` command
    /// (which always includes `"snapshot"` in its JSON response).
    pub from_publish: bool,
    pub base: Option<String>,
    pub main: Option<String>,
    /// The commit HEAD is at (`head`).
    pub head: Option<String>,
    /// Main was caught up into the directory; the main commit it was on before.
    pub caught_up_from: Option<String>,
    pub caught_up_steps: Vec<CaughtUpStep>,
    pub missed_landing: Option<String>,
    /// Files in conflict with main.
    pub main_conflict: Vec<String>,
    /// Whether `status.conflicts` came from the same kernel snapshot as `last_entry`.
    pub has_conflicts: bool,
    /// Unresolved merge conflict paths from CLI (`unresolved`).
    pub unresolved: Vec<String>,
    /// Pending merge target (`merging`).
    pub merging: Option<String>,
    /// Pending external follow target (`following`).
    pub following: Option<String>,
    /// Whether the directory has an unfinished write journal (`unfinished_write`).
    pub unfinished_write: bool,
    /// Conflicts with other open changes: the other change, paths, and `opened_seq`.
    pub peers: Vec<PeerConflict>,
    /// The change's newest landing request from the kernel (`status.queue`).
    pub last_entry: Option<QueueEntry>,
    /// The change's newest unreverted landing from the kernel (`status.last_landed`).
    pub last_landed: Option<LastLanded>,
    /// Reverted landings for this directory computed by CLI (`reverted`).
    pub reverted: Vec<RevertedItem>,
    pub reverted_total: Option<usize>,
    /// Whether this snapshot came from `aigit status --json` (carrying `queue_alarms`).
    pub has_queue_alarms: bool,
    /// Overdue queue entry alarms from `aigit status --json` (`queue_alarms`).
    pub queue_alarms: Vec<QueueAlarm>,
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

fn parse_caught_up_steps(value: &Value) -> Vec<CaughtUpStep> {
    let Some(arr) = value["caught_up_step_list"].as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            Some(CaughtUpStep {
                base: item["base"].as_str()?.into(),
                main: item["main"].as_str()?.into(),
                before_tree: item["before_tree"].as_str()?.into(),
                after_tree: item["after_tree"].as_str()?.into(),
            })
        })
        .collect()
}

impl Snapshot {
    pub fn from(value: &Value) -> Snapshot {
        let status = &value["status"];
        let open = status["change"]["state"] == "open";
        let mut snap = Snapshot {
            machine: text(&status["machine"]).or_else(|| text(&value["machine"])),
            dir_id: text(&value["dir_id"]).filter(|s| !s.is_empty()),
            change: open.then(|| text(&status["change"]["id"])).flatten(),
            change_opened_seq: open
                .then(|| status["change"]["opened_seq"].as_i64())
                .flatten(),
            published: text(&value["published"]),
            from_publish: value.get("snapshot").is_some_and(|v| !v.is_null()),
            base: text(&value["base"]),
            main: text(&value["main"]),
            head: text(&value["head"]),
            caught_up_from: text(&value["caught_up_from"]),
            missed_landing: text(&value["missed_landing"]),
            unresolved: strings(&value["unresolved"]),
            merging: text(&value["merging"]),
            following: text(&value["following"]),
            unfinished_write: value["unfinished_write"].as_bool().unwrap_or(false),
            caught_up_steps: parse_caught_up_steps(value),
            ..Snapshot::default()
        };
        if snap.change.is_some() && status["version"].is_object() {
            snap.version = text(&status["version"]["commit"]);
            snap.version_seq = status["version"]["seq"].as_i64().unwrap_or(0);
            snap.version_tree = text(&status["version"]["tree"]);
            snap.version_base = text(&status["version"]["base"]);
        }
        for conflict in status["conflicts"].as_array().into_iter().flatten() {
            let paths = strings(&conflict["paths"]);
            match conflict["with"].as_str() {
                None => snap.main_conflict.extend(paths),
                Some(with) => snap.peers.push(PeerConflict {
                    with: with.to_string(),
                    paths,
                    opened_seq: conflict["opened_seq"].as_i64(),
                }),
            }
        }
        snap.main_conflict.extend(strings(&value["pending"]));
        snap.main_conflict.sort();
        snap.main_conflict.dedup();
        if snap.change.is_some() {
            snap.has_conflicts = status["conflicts"].is_array();
            snap.last_entry = QueueEntry::from_value(&status["queue"]);
            snap.last_landed = LastLanded::from_value(&status["last_landed"]);
        }
        snap.reverted_total = value["reverted"].as_array().map(|a| {
            value["reverted_total"]
                .as_u64()
                .map_or(a.len(), |n| n as usize)
        });
        snap.reverted = RevertedItem::from_array(&value["reverted"]);
        if let Some(arr) = value.get("queue_alarms").and_then(Value::as_array) {
            snap.has_queue_alarms = true;
            snap.queue_alarms = arr.iter().filter_map(QueueAlarm::from_value).collect();
        }
        snap
    }

    pub fn landing_view(&self) -> LandingView {
        LandingView {
            change: self.change.clone(),
            version: self.version.clone(),
            main: self.main.clone(),
            base: self.base.clone(),
            last_entry: self.last_entry.clone(),
            last_landed: self.last_landed.clone(),
            reverted: self.reverted.clone(),
            reverted_total: self.reverted_total,
            main_conflict_clear: self.has_conflicts && self.main_conflict.is_empty(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Snapshot;
    use serde_json::json;

    #[test]
    fn snapshot_parses_dir_id_and_ignores_null_or_empty() {
        let with_id = Snapshot::from(&json!({
            "ok": true,
            "dir_id": "dir-abc-123",
            "snapshot": "snap-1",
            "status": {}
        }));
        assert_eq!(with_id.dir_id.as_deref(), Some("dir-abc-123"));
        assert!(with_id.from_publish);

        for raw in [
            json!({"ok": true, "dir_id": null, "status": {}}),
            json!({"ok": true, "dir_id": "", "status": {}}),
            json!({"ok": true, "status": {}}),
        ] {
            let snap = Snapshot::from(&raw);
            assert_eq!(snap.dir_id, None, "{raw}");
        }
    }
}
