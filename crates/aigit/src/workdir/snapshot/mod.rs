//! Worktree sampling boundary (`workdir/snapshot/`):
//!
//! Three modes are separated by Rust visibility and receiver mutability:
//! 1. **Read-only sampling** (`peek_tree`, `peek_tree_for_step`, uncommitted
//!    `stage_snapshot`): reads a full worktree tree through an ephemeral
//!    `TempIndex` without touching `aigit-index` or private-index trust.
//!    `peek_tree_for_step` takes `&self` and a `&WriteStep` witness so
//!    write-step verdicts and read-only `status` diagnosis cannot mutate
//!    `WorkDir` or trigger recovery.
//! 2. **Private-index update** (`snapshot`, `StagedSnapshot::commit`,
//!    `SnapshotScope::Full` / `SnapshotScope::Named`): clears private-index
//!    trust and atomically installs `aigit-index` after verifying worktree
//!    liveness.
//! 3. **Path-scoped tree edit** (`SnapshotScope::UserPaths` when trusted and
//!    non-`.`): directly edits `last_tree` along the named paths without
//!    reading, copying, or rewriting `aigit-index`, falling back to a full
//!    private-index scan when rules, missing paths, or trust require it.
mod ignore;
mod index;
mod tree_edit;
mod walk;

#[cfg(test)]
mod tests;

pub(super) use index::{INDEX, StagedSnapshot, TempIndex};
pub(super) use walk::files_below;

use super::WorkDir;
use super::write::WriteStep;
use crate::center::Center;
use aigit_core::error::Result;
use std::path::{Path, PathBuf};

/// What a private-index or path-scoped snapshot scans.
pub(super) enum SnapshotScope<'a> {
    /// Full worktree scan (`sync`, `abandon`, `publish` without `--path`).
    Full,
    /// User-supplied `--path` arguments (`publish --path ...`).
    UserPaths {
        paths: &'a [PathBuf],
        current_dir: &'a Path,
        base: &'a str,
        head: &'a str,
    },
    /// Known repo-relative paths written by `followCommand` (`follow.rs`).
    Named(&'a [String]),
}

/// Result of `WorkDir::snapshot_scope`.
pub(super) struct Snapshot {
    pub tree: String,
    pub mode: &'static str,
}

impl WorkDir {
    /// Read-only worktree tree inspection while evaluating a parsed `WriteStep`
    /// (`step_verdict`, `recover_exit`, read-only `status`). Takes `&self` so
    /// the compiler enforces no state mutation, trust invalidation, or recovery.
    pub(super) fn peek_tree_for_step(&self, _step: &WriteStep) -> Result<String> {
        self.ensure_worktree()?;
        Ok(self.build_full_temp_index()?.into_tree())
    }

    /// Guarded read-only full worktree tree snapshot: refuses half-written
    /// pending writes, and drops its temporary index without disturbing
    /// `aigit-index` or private-index trust.
    pub(super) fn peek_tree(&mut self, center: &Center) -> Result<String> {
        Ok(self.stage_snapshot(center)?.into_tree())
    }

    /// Stage a full worktree snapshot into a temporary index after checking
    /// worktree liveness and pending writes. Dropping the returned handle is
    /// read-only; calling `StagedSnapshot::commit` atomically installs
    /// `aigit-index` and clears private-index trust before writing files.
    pub(super) fn stage_snapshot(&mut self, center: &Center) -> Result<StagedSnapshot> {
        self.ensure_worktree()?;
        self.check_no_pending_write(center)?;
        self.build_full_temp_index()
    }

    /// Single snapshot entry point for full scans, `--path` scans, and
    /// `followCommand` named-path verification (W14).
    pub(super) fn snapshot_scope(
        &mut self,
        center: &Center,
        scope: SnapshotScope<'_>,
    ) -> Result<Snapshot> {
        self.ensure_worktree()?;
        self.check_no_pending_write(center)?;
        match scope {
            SnapshotScope::Full => {
                let tree = self
                    .build_full_temp_index()?
                    .commit_with_failpoint(self, Some("publish_full_index"))?;
                Ok(Snapshot { tree, mode: "full" })
            }
            SnapshotScope::Named(paths) => self.snapshot_named_index(paths),
            SnapshotScope::UserPaths {
                paths,
                current_dir,
                base,
                head,
            } => self.snapshot_user_paths(center, paths, current_dir, base, head),
        }
    }

    /// Full worktree snapshot that atomically updates `aigit-index` and clears
    /// private-index trust (for paths that subsequently write files via `apply`
    /// or `followCommand`).
    pub(crate) fn snapshot(&mut self, center: &Center) -> Result<String> {
        Ok(self.snapshot_scope(center, SnapshotScope::Full)?.tree)
    }

    fn snapshot_user_paths(
        &mut self,
        center: &Center,
        paths: &[PathBuf],
        current_dir: &Path,
        base: &str,
        head: &str,
    ) -> Result<Snapshot> {
        let specs = self.pathspecs(center, paths, current_dir)?;
        self.reject_ignored_dirs(&specs)?;
        let touches_rules = specs.iter().any(|(raw, _)| ignore::is_rule_path(raw));
        if !touches_rules && let Some(prev_tree) = self.trusted_prev_tree(base, head) {
            if specs.iter().any(|(raw, _)| ignore::is_root_spec(raw)) {
                let tree = self
                    .build_full_temp_index()?
                    .commit_with_failpoint(self, Some("publish_paths_index"))?;
                return Ok(Snapshot {
                    tree,
                    mode: "paths",
                });
            }
            if let Some(tree) =
                self.snapshot_tree_paths(&prev_tree, &specs, Some("publish_paths_index"))?
            {
                return Ok(Snapshot {
                    tree,
                    mode: "paths",
                });
            }
        }
        let tree = self
            .build_full_temp_index()?
            .commit_with_failpoint(self, Some("publish_full_index"))?;
        Ok(Snapshot { tree, mode: "full" })
    }
}
