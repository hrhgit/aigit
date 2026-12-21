//! What a work directory remembers locally (`aigit-work.json`): strictly facts
//! the center does not know (plus `change`, a local cache aligned against
//! center `changes.attached` on `WorkDir::load`).
//!
//! Title and labels live only in the center (`changes`/`versions`).
use super::WorkDir;
use super::origin::{
    dir_id, ensure_dir_id, newest_attached, open_for_dir, open_for_dir_fresh, read_dir_id,
};
pub use super::state_slots::{CatchUpBlockedSlot, CatchUpErrorSlot, IndexTrustSlot};
use crate::center::{Center, is_local_dir};
use aigit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(super) const STATE: &str = "aigit-work.json";

/// What a work directory remembers between commands. Lives in its git directory.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, deny_unknown_fields)]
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
    /// Actual worktree updates since the last writing report (base, main, optional snapshot commits).
    /// `caught_up_from` and `caught_up_to` are computed from its first/last entries.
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
    /// Files whose local modifications blocked automatic catch-up (paired with
    /// the `main` commit observed when blocked), reused by `status` and
    /// `dirs --status` without rescanning the workspace.
    #[serde(flatten, default)]
    pub catch_up_blocked: CatchUpBlockedSlot,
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
    /// Paths checked against `to`: those given to the program plus the
    /// directory's own edits it must keep. Empty means checking the whole tree (`follow::examine`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The program said no (or ran out of time) on its last run: files that
    /// look complete do not finish this record, only a later run that succeeds.
    #[serde(default, skip_serializing_if = "is_false")]
    pub failed: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LastLanded {
    pub change: String,
    #[serde(default)]
    pub title: String,
    pub main: String,
}

fn attached_binding(open: &[Value]) -> Option<&Value> {
    let attached: Vec<_> = open
        .iter()
        .filter(|item| item["dir"]["attached"] == true)
        .collect();
    newest_attached(&attached)
}

impl WorkDir {
    /// Read a work directory's `aigit-work.json` directly from its known
    /// `gitdir` without walking parent directories or holding its lock.
    pub fn glance_gitdir(gitdir: &Path) -> Option<State> {
        let text = fs::read_to_string(gitdir.join(STATE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// True when `aigit-work.json` is corrupt/unreadable or has unfinished
    /// `merging`/`following` state (X22). Returns `false` if absent.
    pub fn blocks_readonly_align(gitdir: &Path) -> bool {
        match fs::read_to_string(gitdir.join(STATE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Ok(text) => !serde_json::from_str::<State>(&text)
                .is_ok_and(|s| s.merging.is_none() && s.following.is_none()),
            Err(_) => true,
        }
    }

    /// Local cached state can be lost. Only the stable identity proves enlistment.
    pub(crate) fn is_enlisted(&self) -> bool {
        dir_id(&self.gitdir).is_some()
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
    /// `changes.attached` once in memory. When `readonly` is true (`status`),
    /// a corrupt state file is reported without renaming it on disk (X22).
    pub(super) fn load(&mut self, center: &Center, quiet: bool, readonly: bool) -> Result<()> {
        self.state_dirty.set(false);
        let path = self.gitdir.join(STATE);
        let Some(me) = read_dir_id(&self.gitdir)? else {
            // read_dir_id has verified that neither state nor a worktree
            // journal exists. This is a plain git checkout.
            self.state = State::default();
            return Ok(());
        };
        let refuse = |why: &str| {
            Error::new(
                "unfinished_write",
                format!(
                    "不能接管工作目录记录 {}（{why}）。已保留现场，请先核对原目录和未完成的写入",
                    path.display()
                ),
            )
        };
        match fs::read_to_string(&path) {
            Ok(text) => {
                match serde_json::from_str::<State>(&text) {
                    Ok(state) => self.state = state,
                    // Recover a broken cache as before. A syntactically valid
                    // but unrecognized journal or state must never be replaced.
                    Err(e) if e.is_syntax() || e.is_eof() => {
                        self.mend(&e.to_string(), quiet, readonly)?
                    }
                    Err(e) => return Err(refuse(&e.to_string())),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.state = State::default(),
            Err(e) => return Err(refuse(&e.to_string())),
        }
        self.align_binding(center, quiet, &me);
        Ok(())
    }

    /// Handle a corrupt `aigit-work.json`: start from empty state in memory,
    /// renaming the corrupt file to `.bad` only for writing commands (X22).
    fn mend(&mut self, why: &str, quiet: bool, readonly: bool) -> Result<()> {
        let path = self.gitdir.join(STATE);
        self.state = State::default();
        self.state_dirty.set(!readonly);
        if readonly {
            if !quiet {
                eprintln!(
                    "aigit: 读不了 {}（{why}），未改名原文件，下次写入命令会将其改名留作 .bad",
                    path.display()
                );
            }
            return Ok(());
        }
        let kept = self.gitdir.join(format!("{STATE}.bad"));
        fs::rename(&path, &kept)?;
        if !quiet {
            let (path, kept) = (path.display(), kept.display());
            eprintln!("aigit: 读不了 {path}（{why}），原文件改名留在 {kept}");
        }
        Ok(())
    }

    /// Recover the local binding from the attached change in the center.
    fn align_binding(&mut self, center: &Center, quiet: bool, me: &str) {
        // F31: spread may have prefetched a binding before `new` closed it.
        // Even an empty local binding must agree before we trust the snapshot.
        let mut open = open_for_dir(center, me);
        if let Ok(items) = &open {
            let attached = attached_binding(items).and_then(|item| item["id"].as_str());
            if attached == self.state.change.as_deref() {
                return;
            }
            open = open_for_dir_fresh(center, me);
        }
        let open = match open {
            Ok(open) => open,
            Err(e) => {
                if !quiet {
                    eprintln!("aigit: 没能查中心记着这个目录在做哪个改动：{}", e.message);
                }
                self.verify_local_change(center, me);
                return;
            }
        };
        let binding = attached_binding(&open);
        if let Some(center_item) = binding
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
        } else if binding.is_none() {
            self.verify_local_change(center, me);
        }
    }

    fn verify_local_change(&mut self, center: &Center, me: &str) {
        let Some(local) = self.state.change.clone() else {
            return;
        };
        let resp =
            center.ask(json!({"op": "changes", "ids": [&local], "with": ["dir"], "on_disk": true}));
        let state = match resp {
            Ok(v) => {
                let item = &v["changes"][0];
                if item["ok"] == true {
                    let Ok(machine) = center.machine_id() else {
                        return;
                    };
                    if !is_local_dir(item, me, &machine) || item["dir"]["attached"] != true {
                        Some("detached".to_string())
                    } else {
                        Some(item["state"].as_str().unwrap_or("").to_string())
                    }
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
            // re-record a change lost by the center (`tests/power.rs`).
            None if self.state.last_version.is_none() => {
                self.forget();
                self.state_dirty.set(true);
            }
            _ => {}
        }
    }

    pub fn save(&self) -> Result<()> {
        // `new` and the first publish may persist state before `connect`.
        ensure_dir_id(&self.gitdir)?;
        let tmp = self.gitdir.join(format!("{STATE}.tmp"));
        fs::write(&tmp, serde_json::to_string_pretty(&self.state)?)?;
        fs::rename(&tmp, self.gitdir.join(STATE))?;
        self.state_dirty.set(false);
        Ok(())
    }

    /// Persist in-memory state updates (from `align_binding` or `refresh_merging`)
    /// for writing commands, without enlisting an unrelated directory.
    pub(crate) fn save_if_dirty(&self) -> Result<()> {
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
        self.base_against_inner(center, main, true)
    }

    /// Trunk baseline for reports: ignores `merging` while an unsettled write
    /// journal is on disk or an automatic catch-up has not moved HEAD yet.
    pub(super) fn reported_base_against(
        &mut self,
        center: &Center,
        main: &str,
        unfinished_write: bool,
    ) -> Result<String> {
        let use_merging = !unfinished_write && !self.state.merging.as_ref().is_some_and(|m| m.auto);
        self.base_against_inner(center, main, use_merging)
    }

    fn base_against_inner(
        &mut self,
        center: &Center,
        main: &str,
        use_merging: bool,
    ) -> Result<String> {
        self.refresh_merging(center)?;
        if let Some(last) = self.state.caught_up_to()
            && !center.git.is_ancestor(last, &self.head()?)?
        {
            self.clear_steps();
        }
        if use_merging && let Some(m) = &self.state.merging {
            return Ok(m.main.clone());
        }
        let head = self.head()?;
        base_for_head(center, &head, main)?
            .ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))
    }
}

/// Shared trunk baseline calculation for `WorkDir::base_against` and
/// `dirs --status`, including criss-cross `Aigit-Catch-Up` merge handling.
pub(super) fn base_for_head(center: &Center, head: &str, main: &str) -> Result<Option<String>> {
    let Some(mb) = center.git.merge_base(head, main)? else {
        return Ok(None);
    };
    // Criss-cross merge: when HEAD is a catch-up commit `[C, M]` and `main`
    // merged `[M, C]`, `merge-base` may pick the non-trunk parent `C` over `M`.
    if let Ok(info) = center.git.commit_info(head)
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
            return Ok(Some(caught.clone()));
        }
    }
    Ok(Some(mb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unrecognized_worktree_records() {
        for raw in [
            r#"{"applying":{"from":"a","to":"b"}}"#,
            r#"{"caught_up_steps":[["a","b","c","d"]]}"#,
        ] {
            assert!(serde_json::from_str::<State>(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn index_trust_preserves_flat_json_keys_and_rejects_partial_state() {
        assert_eq!(
            serde_json::from_str::<State>("{}").unwrap().index.get(),
            None
        );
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
        assert_eq!(
            (&raw["index_tree"], &raw["index_head"], &raw["index_base"]),
            (&json!("t1"), &json!("h1"), &json!("b1"))
        );
        assert!(raw.get("title").is_none() && raw.get("labels").is_none());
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
