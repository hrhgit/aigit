//! What a work directory remembers locally (`aigit-work.json`): strictly facts
//! the center does not know (plus `change`, a local cache aligned against
//! center `changes.attached` on `WorkDir::load`).
//!
//! Title and labels live only in the center (`changes`/`versions`).
use super::WorkDir;
use super::origin::{dir_id, ensure_dir_id, newest_attached, open_for_dir, open_for_dir_fresh};
use crate::center::Center;
use aigit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(super) const STATE: &str = "aigit-work.json";

/// What a work directory remembers between commands. Lives in its git directory.
/// Obsolete fields from older formats are documented in `compat.rs`.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct State {
    /// Cache of center `changes.attached`: the change being worked on here.
    pub change: Option<String>,
    /// Title requested by `aigit new <title>` before a change exists in center.
    /// Consumed and cleared on the first publish (never cached for active changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_title: Option<String>,
    pub last_version: Option<String>,
    pub last_tree: Option<String>,
    pub last_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_head: Option<String>,
    /// The private index is usable for a path-only publish only while it
    /// still contains this last recorded version on the same base and HEAD.
    #[serde(flatten, default)]
    pub index: IndexTrustSlot,
    /// O(1) stamp of `<gitdir>/index` when `aigit-index` last synced force-added
    /// ignored paths from the user's real index (`real_index.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_index_stamp: Option<String>,
    /// The files already contain `main`, but HEAD does not say so yet.
    pub merging: Option<Merging>,
    /// Compatibility field for 0.3 worktrees (see `compat::import_applying`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applying: Option<TreeMove>,
    /// A program from outside was asked to bring main in
    /// (`aigit.followCommand`), and nobody has looked yet whether it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub following: Option<Following>,
    /// Files that were left with conflict markers or non-text conflicts.
    pub unresolved: Vec<String>,
    /// `<mode>:<oid>` left on disk for non-marker conflicts (symlink/binary, W06).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unresolved_entries: BTreeMap<String, String>,
    /// Events up to here have been shown.
    pub cursor: i64,
    /// Main was brought in here while no command was running here (`catch_up`),
    /// and no writing command run here has cleared it yet.
    pub caught_up_from: Option<String>,
    /// Baseline `main` commit reached by the latest automatic catch-up before
    /// a writing command clears it (`caught_up_from`..`caught_up_to`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caught_up_to: Option<String>,
    /// Actual worktree updates since the last writing report (base, main, optional snapshot commits).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub caught_up_steps: Vec<super::caught_steps::CaughtStep>,
    /// A change closed automatically by `catch_up` after its landing reached
    /// main; shown by `status` until the next writing command replaces/clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_landed: Option<LastLanded>,
    /// Last error from automatic catch-up (`spread`/`follow`/`align`), paired
    /// with the `main` commit it failed at. Computed on display; never cleared
    /// by `status`.
    #[serde(flatten, default)]
    pub catch_up_error: CatchUpErrorSlot,
}

/// Atomic triple recording when `aigit-index` can be trusted for `publish --path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexTrust {
    pub tree: String,
    pub head: String,
    pub base: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct RawIndexTrust {
    index_tree: Option<String>,
    index_head: Option<String>,
    index_base: Option<String>,
}

/// Optional `IndexTrust` serialized as flat top-level keys `index_tree` /
/// `index_head` / `index_base`. Any missing or partial triple loads as `None`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(from = "RawIndexTrust", into = "RawIndexTrust")]
pub struct IndexTrustSlot(Option<IndexTrust>);

impl From<RawIndexTrust> for IndexTrustSlot {
    fn from(raw: RawIndexTrust) -> Self {
        match (raw.index_tree, raw.index_head, raw.index_base) {
            (Some(tree), Some(head), Some(base)) => Self(Some(IndexTrust { tree, head, base })),
            _ => Self(None),
        }
    }
}

impl From<IndexTrustSlot> for RawIndexTrust {
    fn from(slot: IndexTrustSlot) -> Self {
        match slot.0 {
            Some(IndexTrust { tree, head, base }) => Self {
                index_tree: Some(tree),
                index_head: Some(head),
                index_base: Some(base),
            },
            None => Self::default(),
        }
    }
}

impl IndexTrustSlot {
    pub fn get(&self) -> Option<&IndexTrust> {
        self.0.as_ref()
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// Update the trust triple. Returns `true` when it changed.
    pub fn set(&mut self, tree: &str, head: &str, base: &str) -> bool {
        if let Some(cur) = &self.0
            && cur.tree == tree
            && cur.head == head
            && cur.base == base
        {
            return false;
        }
        self.0 = Some(IndexTrust {
            tree: tree.to_string(),
            head: head.to_string(),
            base: base.to_string(),
        });
        true
    }

    /// Clear the trust triple. Returns `true` if one was set.
    pub fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }
}

/// Automatic catch-up error recorded alongside the `main` commit it failed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchUpError {
    pub message: String,
    pub main: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct RawCatchUpError {
    #[serde(skip_serializing_if = "Option::is_none")]
    catch_up_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catch_up_error_main: Option<String>,
}

/// Optional `CatchUpError` serialized as flat keys `catch_up_error` and
/// `catch_up_error_main`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(from = "RawCatchUpError", into = "RawCatchUpError")]
pub struct CatchUpErrorSlot(Option<CatchUpError>);

impl From<RawCatchUpError> for CatchUpErrorSlot {
    fn from(raw: RawCatchUpError) -> Self {
        match raw.catch_up_error {
            Some(message) if !message.is_empty() => Self(Some(CatchUpError {
                message,
                main: raw.catch_up_error_main.filter(|m| !m.is_empty()),
            })),
            _ => Self(None),
        }
    }
}

impl From<CatchUpErrorSlot> for RawCatchUpError {
    fn from(slot: CatchUpErrorSlot) -> Self {
        match slot.0 {
            Some(CatchUpError { message, main }) => Self {
                catch_up_error: Some(message),
                catch_up_error_main: main,
            },
            None => Self::default(),
        }
    }
}

impl CatchUpErrorSlot {
    pub fn set(&mut self, message: impl Into<String>, main: impl Into<String>) {
        self.0 = Some(CatchUpError {
            message: message.into(),
            main: Some(main.into()),
        });
    }

    pub fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }

    pub fn message(&self) -> Option<&str> {
        self.0.as_ref().map(|e| e.message.as_str())
    }

    pub fn matches_main(&self, main: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|e| e.main.as_deref() == Some(main))
    }

    /// Computed display value: visible when `main` is still the commit where
    /// catch-up failed and the directory has not yet reached `main`.
    pub fn visible(&self, main: &str, at_main: bool, merging: bool) -> Option<&str> {
        let err = self.0.as_ref()?;
        if err.main.as_deref() != Some(main) {
            return None;
        }
        if at_main && !merging {
            return None;
        }
        Some(err.message.as_str())
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Merging {
    pub main: String,
    pub head: String,
    /// Full branch ref name (`refs/heads/...`), or `None` when HEAD was detached.
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto: bool,
    /// Main baseline and actual tree endpoints for an automatic follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_step: Option<[String; 3]>,
    /// Effective base tree for `compute_finalize_head` when following an own
    /// landing on a directory with local commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_base: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TreeMove {
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Following {
    pub main: String,
    pub base: String,
    pub head: String,
    /// Full branch ref name (`refs/heads/...`), or `None` when HEAD was detached.
    pub branch: Option<String>,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_base: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LastLanded {
    pub change: String,
    #[serde(default)]
    pub title: String,
    pub main: String,
}

impl WorkDir {
    /// Read a work directory's `aigit-work.json` directly from its known
    /// `gitdir` without walking parent directories or holding its lock.
    pub fn glance_gitdir(gitdir: &Path) -> Option<State> {
        let text = fs::read_to_string(gitdir.join(STATE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Whether this work directory has an `aigit-work.json` state file.
    pub(crate) fn is_enlisted(&self) -> bool {
        self.gitdir.join(STATE).is_file()
    }

    /// From now on this is a work directory of ours.
    pub fn enlist(&self) -> Result<()> {
        ensure_dir_id(&self.gitdir)?;
        if self.gitdir.join(STATE).is_file() {
            return Ok(());
        }
        self.save()
    }

    /// Load `aigit-work.json` and align `state.change` against center
    /// `changes.attached` once in memory (never writes `aigit-work.json` so
    /// read-only commands such as `status` leave disk untouched).
    pub(super) fn load(&mut self, center: &Center, quiet: bool) {
        self.state_dirty.set(false);
        let read = fs::read_to_string(self.gitdir.join(STATE));
        match read.map(|text| serde_json::from_str::<State>(&text)) {
            Ok(Ok(state)) => self.state = state,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.state = State::default(),
            Err(e) => self.mend(&e.to_string(), quiet),
            Ok(Err(e)) => self.mend(&e.to_string(), quiet),
        }
        self.align_binding(center, quiet);
    }

    /// Move a corrupt `aigit-work.json` aside to `aigit-work.json.bad` and
    /// start from empty state in memory (persisted on the next writing command).
    fn mend(&mut self, why: &str, quiet: bool) {
        let path = self.gitdir.join(STATE);
        let kept = self.gitdir.join(format!("{STATE}.bad"));
        let _ = fs::rename(&path, &kept);
        self.state = State::default();
        self.state_dirty.set(true);
        if !quiet {
            let (path, kept) = (path.display(), kept.display());
            eprintln!("aigit: 读不了 {path}（{why}），原文件改名留在 {kept}");
        }
    }

    /// Recover the local binding from the attached change in the center.
    fn align_binding(&mut self, center: &Center, quiet: bool) {
        let Some(me) = dir_id(&self.gitdir) else {
            self.verify_local_change(center);
            return;
        };
        let mut open = match open_for_dir(center, &me) {
            Ok(pair) => pair,
            Err(e) => {
                if !quiet {
                    eprintln!("aigit: 没能查中心记着这个目录在做哪个改动：{}", e.message);
                }
                self.verify_local_change(center);
                return;
            }
        };
        // F31: if the same-command cache disagrees with local `state.change`,
        // bypass cache once under `aigit-work.lock` to avoid stale binding flips.
        let attached_matches_local = self.state.change.as_deref().is_none_or(|local| {
            open.iter()
                .any(|item| item["id"].as_str() == Some(local) && item["dir"]["attached"] == true)
        });
        if !attached_matches_local && let Ok(fresh) = open_for_dir_fresh(center, &me) {
            open = fresh;
        }
        let attached: Vec<_> = open
            .iter()
            .filter(|item| item["dir"]["attached"] == true)
            .collect();
        if let Some(center_item) = newest_attached(&attached)
            && let Some(center_change) = center_item["id"].as_str()
        {
            if self.state.change.as_deref() != Some(center_change) {
                if self.state.change.is_none() && !quiet {
                    eprintln!(
                        "aigit: 这个目录没记着在做哪个改动，中心记着这里在做改动 {center_change}：接着做"
                    );
                }
                self.forget();
                self.state.change = Some(center_change.to_string());
                let latest = &center_item["latest"];
                // With multiple versions the newest may belong to another writer.
                // recall() identifies the local version from the worktree before adopt.
                if latest["seq"] == 1 {
                    self.state.last_version = latest["commit"].as_str().map(str::to_owned);
                    self.state.last_tree = latest["tree"].as_str().map(str::to_owned);
                    self.state.last_base = latest["base"].as_str().map(str::to_owned);
                    self.state.last_head = latest["head"].as_str().map(str::to_owned);
                }
                self.state_dirty.set(true);
            }
        } else if attached.is_empty() {
            self.verify_local_change(center);
        }
    }

    fn verify_local_change(&mut self, center: &Center) {
        let Some(local) = self.state.change.clone() else {
            return;
        };
        let resp =
            center.ask(json!({"op": "changes", "ids": [&local], "with": ["dir"], "on_disk": true}));
        let state = match resp {
            Ok(v) => {
                let item = &v["changes"][0];
                if item["ok"] == true && item["dir"]["attached"] == false {
                    Some("detached".to_string())
                } else if item["ok"] == true {
                    Some(item["state"].as_str().unwrap_or("").to_string())
                } else if item["error"] == "not_found" {
                    None
                } else {
                    return;
                }
            }
            Err(_) => return,
        };
        match state.as_deref() {
            Some(s) if s != "open" => {
                self.forget();
                self.state_dirty.set(true);
            }
            // Local change id never reached center (no `last_version` recorded).
            // When `last_version` is present, keep it so power-cut recovery can
            // re-record a change lost by SQLite (`tests/power.rs`).
            None if self.state.last_version.is_none() => {
                self.forget();
                self.state_dirty.set(true);
            }
            _ => {}
        }
    }

    pub fn save(&self) -> Result<()> {
        let tmp = self.gitdir.join(format!("{STATE}.tmp"));
        fs::write(&tmp, serde_json::to_string_pretty(&self.state)?)?;
        fs::rename(&tmp, self.gitdir.join(STATE))?;
        self.state_dirty.set(false);
        Ok(())
    }

    /// Persist in-memory state updates (from `align_binding` or `refresh_merging`)
    /// for writing commands, without enlisting an unrelated directory.
    pub(super) fn save_if_dirty(&self) -> Result<()> {
        if self.state_dirty.get() && (self.is_enlisted() || self.state.change.is_some()) {
            self.save()?;
        }
        Ok(())
    }

    /// Clear local binding and cached version/index fields.
    pub(super) fn forget(&mut self) {
        self.state.change = None;
        self.state.next_title = None;
        self.state.last_version = None;
        self.state.last_tree = None;
        self.state.last_base = None;
        self.state.last_head = None;
        self.state.index.clear();
    }

    /// Clear stale `merging` and resolved `unresolved` entries in memory when
    /// HEAD moved off `m.head`. Never writes disk; writing callers persist via
    /// `save_if_dirty()`.
    pub(super) fn refresh_merging(&mut self, center: &Center) -> Result<()> {
        let Some(m) = &self.state.merging else {
            return Ok(());
        };
        let head = self.head()?;
        if center.git.is_ancestor(&m.head, &head)? {
            return Ok(());
        }
        if matches!(
            super::worktree::locate_at(&self.git, &self.root, &self.gitdir),
            super::worktree::Location::Live { .. }
        ) {
            self.state.merging = None;
            let all = self.state.unresolved.clone();
            let kept: Vec<String> = all
                .iter()
                .filter(|p| self.is_path_unresolved(center, p, &all).unwrap_or(true))
                .cloned()
                .collect();
            self.state.unresolved = kept;
            self.state
                .unresolved_entries
                .retain(|k, _| self.state.unresolved.contains(k));
            self.state_dirty.set(true);
        }
        Ok(())
    }

    /// The commit on `main` that the files are based on, computed against an
    /// already-known `main` commit. Updates stale `merging`/`unresolved` in
    /// memory only (read-only on disk).
    pub(super) fn base_against(&mut self, center: &Center, main: &str) -> Result<String> {
        self.refresh_merging(center)?;
        if let Some(last) = self.state.caught_up_to.as_deref()
            && !center.git.is_ancestor(last, &self.head()?)?
        {
            self.clear_steps();
        }
        if let Some(m) = &self.state.merging {
            return Ok(m.main.clone());
        }
        let head = self.head()?;
        let mb = center
            .git
            .merge_base(&head, main)?
            .ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))?;
        // Criss-cross merge: when HEAD is a catch-up commit `[C, M]` and `main`
        // merged `[M, C]`, `merge-base` may pick the non-trunk parent `C` over `M`.
        if let Ok(info) = center.git.commit_info(&head)
            && info.parents.len() == 2
            && info
                .trailers(aigit_core::trailers::CATCH_UP)
                .iter()
                .any(|v| v == &info.parents[1])
        {
            let caught = &info.parents[1];
            if caught != &mb
                && center.git.is_ancestor(caught, main)?
                && !center.git.is_ancestor(caught, &mb)?
            {
                return Ok(caught.clone());
            }
        }
        Ok(mb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_worktree_state_ignores_obsolete_revert_list() {
        let old: State = serde_json::from_value(serde_json::json!({
            "change": "current", "absorbed_reverts": ["previous"]
        }))
        .unwrap();
        assert_eq!(old.change.as_deref(), Some("current"));
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("absorbed_reverts")
                .is_none()
        );
    }

    #[test]
    fn index_trust_preserves_flat_json_keys_and_rejects_partial_state() {
        let empty: State = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.index.get(), None);

        let nulls: State =
            serde_json::from_str(r#"{"index_tree": null, "index_head": null, "index_base": null}"#)
                .unwrap();
        assert_eq!(nulls.index.get(), None);

        let partial: State =
            serde_json::from_str(r#"{"index_tree": "t1", "index_head": null, "index_base": "b1"}"#)
                .unwrap();
        assert_eq!(partial.index.get(), None);

        let mut st = State::default();
        assert!(st.index.set("t1", "h1", "b1"));
        assert!(!st.index.set("t1", "h1", "b1"));
        let raw = serde_json::to_value(&st).unwrap();
        assert_eq!(raw["index_tree"], "t1");
        assert_eq!(raw["index_head"], "h1");
        assert_eq!(raw["index_base"], "b1");
        assert!(raw.get("title").is_none());
        assert!(raw.get("labels").is_none());
    }

    #[test]
    fn catch_up_error_matches_main_while_behind() {
        let missing_main: State =
            serde_json::from_str(r#"{"change":"c1","catch_up_error":"boom"}"#).unwrap();
        assert_eq!(missing_main.change.as_deref(), Some("c1"));
        assert_eq!(
            missing_main.catch_up_error.visible("m1", false, false),
            None
        );

        let mut st = State::default();
        st.catch_up_error.set("err", "m1");
        assert_eq!(st.catch_up_error.visible("m1", false, false), Some("err"));
        assert_eq!(st.catch_up_error.visible("m1", true, false), None);
        assert_eq!(st.catch_up_error.visible("m1", true, true), Some("err"));
        assert_eq!(st.catch_up_error.visible("m2", false, false), None);
    }
}
