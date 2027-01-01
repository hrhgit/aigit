//! Work-directory write protection, real-index management, finalization, and
//! crash recovery.
//!
//! Callers outside this module (`mirror`, `mainhook`, and the rest of
//! `workdir`) decide targets, locks, and business transitions, and work
//! through this narrow entry rather than internal index copies, journal
//! fields, or raw rollback primitives.
//!
//! Snapshot-side real-index reading stays in `workdir::real_index`.

mod apply;
mod checkout_index;
mod finalize;
mod index_guard;
mod index_undo;
mod partial_file;
mod recover_exit;
mod recover_files;
mod ref_move;
mod step_verdict;

// Crate-facing entry (for `mirror` and `mainhook`, plus `workdir`).
pub(crate) use apply::IndexMove;
pub(crate) use index_guard::{IndexWrite, StagedPlan, staged_why};
pub use recover_exit::sync_recover;
pub(crate) use recover_files::{MAIN_JOURNAL, WORK_JOURNAL, WriteStep, raced_past};

// Workdir-internal entry (invisible outside `crate::workdir`).
pub(super) use apply::witnessed_index_lock;
pub(super) use finalize::FinalizeOutcome;
pub(super) use index_guard::FollowSample;
pub(super) use index_undo::{
    IndexEntry, RawDiffEntry, diff_cached_index, diff_tree_entries, path_to_utf8,
};
use recover_files::Action;
pub(super) use recover_files::Taken;

use super::TreeMove;

impl WriteStep {
    pub(crate) fn follow(
        git_dir: String,
        branch: String,
        from: String,
        to: String,
        files: TreeMove,
    ) -> Self {
        Self::new(git_dir, Some(branch), from, to, files, Action::Follow)
    }

    pub(crate) fn replay(
        git_dir: String,
        branch: String,
        from: String,
        to: String,
        files: TreeMove,
    ) -> Self {
        Self::new(git_dir, Some(branch), from, to, files, Action::Replay)
    }

    pub(super) fn abandon(
        git_dir: String,
        branch: Option<String>,
        from: String,
        to: String,
        files: TreeMove,
    ) -> Self {
        Self::new(git_dir, branch, from, to, files, Action::Abandon)
    }

    pub(super) fn adopt(
        git_dir: String,
        branch: Option<String>,
        head: String,
        files: TreeMove,
        version: Taken,
    ) -> Self {
        Self::new(
            git_dir,
            branch,
            head.clone(),
            head,
            files,
            Action::Adopt { version },
        )
    }

    pub(crate) fn git_dir(&self) -> &str {
        &self.git_dir
    }

    pub(crate) fn files(&self) -> &TreeMove {
        &self.files
    }
}

#[cfg(test)]
mod tests {
    use super::step_verdict::STEP_FORMAT;
    use super::{Action, Taken, TreeMove, WriteStep};
    use serde_json::Value;

    fn sample_files() -> TreeMove {
        TreeMove {
            from: "1111111111111111111111111111111111111111".into(),
            to: "2222222222222222222222222222222222222222".into(),
        }
    }

    #[test]
    fn write_step_constructors_preserve_wire_layout_and_round_trip() {
        let follow = WriteStep::follow(
            ".".into(),
            "refs/heads/main".into(),
            "aaaa".into(),
            "bbbb".into(),
            sample_files(),
        );
        let raw: Value = serde_json::to_value(&follow).unwrap();
        assert_eq!(raw["git_dir"], ".");
        assert_eq!(raw["branch"], "refs/heads/main");
        assert_eq!(raw["action"], "follow");
        assert_eq!(raw["format"], STEP_FORMAT);
        assert!(raw.get("index").is_none());
        assert!(raw.get("ref_to").is_none());
        let path = std::path::Path::new("mainhook.json");
        let parsed = WriteStep::parse(path, &serde_json::to_vec(&follow).unwrap()).unwrap();
        assert_eq!(parsed.git_dir(), ".");
        assert_eq!(parsed.branch.as_deref(), Some("refs/heads/main"));
        assert_eq!(parsed.files().from, sample_files().from);
        assert_eq!(parsed.files().to, sample_files().to);
        assert!(matches!(parsed.action, Action::Follow));
        assert!(parsed.index.is_none());
        for invalid in ["", "..", "/elsewhere", "worktrees/../x", "worktrees/a/b"] {
            let mut record = raw.clone();
            record["git_dir"] = invalid.into();
            assert!(WriteStep::parse(path, &serde_json::to_vec(&record).unwrap()).is_err());
        }

        let replay = WriteStep::replay(
            ".".into(),
            "refs/heads/main".into(),
            "aaaa".into(),
            "cccc".into(),
            sample_files(),
        );
        assert_eq!(serde_json::to_value(&replay).unwrap()["action"], "replay");

        let abandon = WriteStep::abandon(
            "worktrees/w1".into(),
            None,
            "aaaa".into(),
            "bbbb".into(),
            sample_files(),
        );
        assert_eq!(serde_json::to_value(&abandon).unwrap()["action"], "abandon");

        let adopt = WriteStep::adopt(
            "worktrees/w1".into(),
            Some("refs/heads/aigit/w1".into()),
            "aaaa".into(),
            sample_files(),
            Taken {
                commit: "v1".into(),
                tree: "t1".into(),
                base: "b1".into(),
                head: None,
            },
        );
        assert_eq!(adopt.from, "aaaa");
        assert_eq!(adopt.to, "aaaa");
        assert_eq!(
            serde_json::to_value(&adopt).unwrap()["action"]["adopt"]["version"]["commit"],
            "v1"
        );
    }
}
