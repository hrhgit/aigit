//! Work-directory identity (`aigit-dir-id`), center attachment queries, and
//! `dir.gone` enrichment for `show`/`latest`.
use super::WorkDir;
use crate::center::{Center, is_local_dir};
use aigit_core::error::{Error, Result};
use aigit_core::names;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// A stable id created before the first local record or publish. A directory
/// made later under the same name has another one.
pub(super) const DIR_ID: &str = "aigit-dir-id";

/// The id of the work directory whose git directory is `gitdir`, if it has one.
pub(crate) fn dir_id(gitdir: &Path) -> Option<String> {
    read_dir_id(gitdir).ok().flatten()
}

pub(super) fn read_dir_id(gitdir: &Path) -> Result<Option<String>> {
    match fs::read_to_string(gitdir.join(DIR_ID)) {
        Ok(text) if !text.trim().is_empty() => return Ok(Some(text.trim().to_string())),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !gitdir.join(super::state::STATE).try_exists()?
                && !gitdir.join(super::write::WORK_JOURNAL).try_exists()?
            {
                return Ok(None);
            }
        }
        Err(e) => return Err(e.into()),
    }
    Err(Error::new(
        "unfinished_write",
        format!(
            "{} 缺少有效的 {DIR_ID}，保留现场，不自动接管",
            gitdir.display()
        ),
    ))
}

/// Create `aigit-dir-id` if absent and return the directory's persistent id.
pub(super) fn ensure_dir_id(gitdir: &Path) -> Result<String> {
    if let Some(id) = read_dir_id(gitdir)? {
        return Ok(id);
    }
    let id = names::new_id()?;
    let tmp = gitdir.join(format!("{DIR_ID}.tmp"));
    fs::write(&tmp, &id)?;
    fs::rename(&tmp, gitdir.join(DIR_ID))?;
    Ok(id)
}

/// Directory identity captured at scan time and re-verified inside
/// `aigit-work.lock` before entering recovery (`WorkDir::with_lock`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirIdentity(pub String);

/// Only a stable id identifies a managed directory. An old state file by
/// itself never authorizes discovery, recovery or writing.
pub(crate) fn tracked_identity(gitdir: &Path) -> Option<DirIdentity> {
    match read_dir_id(gitdir) {
        Ok(Some(id)) => Some(DirIdentity(id)),
        Ok(None) => None,
        Err(e) => {
            super::worktree::warn_unreachable_once(gitdir, &e.message);
            None
        }
    }
}

/// Ordering key for open attached changes of the same directory: newest wins.
pub(super) fn attached_order_key(item: &Value) -> (i64, i64, &str) {
    (
        item["opened_seq"].as_i64().unwrap_or(0),
        item["created"].as_i64().unwrap_or(0),
        item["id"].as_str().unwrap_or(""),
    )
}

/// Pick the newest open attached change among `items` (W26).
pub(super) fn newest_attached<'a>(items: &[&'a Value]) -> Option<&'a Value> {
    items.iter().copied().max_by_key(|c| attached_order_key(c))
}

/// All open changes on this machine whose recorded `dir.id` matches `dir_id`
/// (both `dir.attached == true` and detached reopened changes). Reuses the
/// fresh same-command cache when available.
pub(super) fn open_for_dir(center: &Center, dir_id: &str) -> Result<Vec<Value>> {
    if let Some(hit) = center.cached_open_for_dir(dir_id) {
        return Ok(hit);
    }
    open_for_dir_fresh(center, dir_id)
}

/// Fresh kernel query for all open changes belonging to `dir_id` on this
/// machine, bypassing any same-command cache.
pub(super) fn open_for_dir_fresh(center: &Center, dir_id: &str) -> Result<Vec<Value>> {
    let resp = center.ask(json!({
        "op": "changes",
        "open": true,
        "dir_id": dir_id,
        "with": ["dir"],
        "on_disk": true,
    }))?;
    let mut raw = resp["changes"].as_array().cloned().unwrap_or_default();
    if raw.is_empty() {
        return Ok(raw);
    }
    let ours = center.machine_id()?;
    raw.retain(|c| is_local_dir(c, dir_id, &ours));
    Ok(raw)
}

/// Whether the work directory a change was published from (`dir` of `show`) is
/// gone, using `worktree::locate_gitdir`. `None`: another machine or no `git_dir`.
/// `Location::Unreachable` maps to `Some(false)` (matches `worktree_locate.rs`
/// and `docs/core/commands.md` JSON contract: `null` is reserved for other machines).
fn origin_gone(center: &Center, dir: &Value) -> Option<bool> {
    let ours = center.machine_id().ok()?;
    if dir["machine"].as_str() != Some(ours.as_str()) {
        return None;
    }
    let git_dir = dir["git_dir"].as_str()?;
    Some(matches!(
        super::worktree::locate_gitdir(center, git_dir, dir["id"].as_str()),
        super::worktree::Location::Gone
    ))
}

/// `show`/`latest`'s answer, enriched with whether the directory of the change
/// is gone (`dir.gone`; `null` when this machine cannot tell).
pub fn tell_gone(center: &Center, shown: &mut Value) {
    if shown["dir"].is_object() {
        let gone = origin_gone(center, &shown["dir"]);
        shown["dir"]["gone"] = json!(gone);
    }
}

/// Treat all appearances of one directory in a response as one observation.
/// Later requests check the filesystem again, even if the center has no new events.
pub(crate) fn tell_gone_batch(center: &Center, changes: &mut [Value]) {
    let mut observed = HashMap::new();
    for change in changes {
        let Some(dir) = change.get_mut("dir").filter(|dir| dir.is_object()) else {
            continue;
        };
        let field = |key| dir[key].as_str().map(str::to_owned);
        let key = (field("machine"), field("git_dir"), field("id"));
        let gone = observed
            .entry(key)
            .or_insert_with(|| origin_gone(center, dir));
        dir["gone"] = json!(*gone);
    }
}

impl WorkDir {
    /// Path of this work directory's gitdir relative to `center.git.common`
    /// (`"."` for the main checkout, `"worktrees/<name>"` for linked worktrees).
    pub(crate) fn git_dir_rel(&self, center: &Center) -> String {
        match self.gitdir.strip_prefix(&center.git.common) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => self.gitdir.to_string_lossy().into_owned(),
        }
    }

    /// Build the `dir` origin object sent to the kernel along with `publish`:
    /// machine, worktree path, git directory (relative to common dir), and id.
    pub(super) fn own(&self, center: &Center) -> Result<Value> {
        let id = ensure_dir_id(&self.gitdir)?;
        let dir = self.git_dir_rel(center);
        Ok(json!({
            "machine": center.machine_id()?,
            "path": self.root.to_string_lossy(),
            "git_dir": dir,
            "id": id,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{DIR_ID, DirIdentity, tracked_identity};
    use crate::center::Center;
    use crate::workdir::{LOCK, TryOpenChecked, WorkDir, state::STATE, worktree};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct TempRepo {
        root: PathBuf,
        repo: PathBuf,
        center: Center,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("aigit-test-identity-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let repo = root.join("repo");
            fs::create_dir_all(&repo).unwrap();
            let mut this = Self {
                root: root.clone(),
                repo: repo.clone(),
                center: {
                    run_git(&root, &repo, &["init", "-q", "-b", "main"]);
                    run_git(&root, &repo, &["config", "user.name", "tester"]);
                    run_git(
                        &root,
                        &repo,
                        &["config", "user.email", "tester@example.invalid"],
                    );
                    run_git(
                        &root,
                        &repo,
                        &["commit", "--allow-empty", "-q", "-m", "init"],
                    );
                    let common = Center::common_dir(&repo).unwrap();
                    Center::init(&common, &repo, Some("main")).unwrap()
                },
            };
            let _ = &mut this;
            this
        }

        fn add_worktree(&self, name: &str) -> (PathBuf, PathBuf) {
            let wt = self.root.join(name);
            run_git(
                &self.root,
                &self.repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("aigit/{name}"),
                    wt.to_str().unwrap(),
                    "main",
                ],
            );
            let gd = self.center.git.common.join("worktrees").join(name);
            (wt, gd)
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn run_git(home: &Path, dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    }

    #[test]
    fn cached_directory_matches_require_the_local_machine() {
        let tmp = TempRepo::new("machine");
        let ours = tmp.center.machine_id().unwrap();
        let rows = vec![
            serde_json::json!({"ok":true, "dir":{"id":"same"}}),
            serde_json::json!({"ok":true, "dir":{"id":"same","machine":""}}),
            serde_json::json!({"ok":true, "dir":{"id":"same","machine":"another"}}),
            serde_json::json!({"ok":true, "dir":{"id":"different","machine":ours}}),
            serde_json::json!({"ok":false, "dir":{"id":"same","machine":ours}}),
            serde_json::json!({"ok":true, "dir":{"id":"same","machine":ours}}),
        ];
        tmp.center.seed_attached_snap(String::new(), rows);
        let items = tmp.center.cached_open_for_dir("same").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["dir"]["machine"], ours);
        assert_eq!(items[0]["dir"]["id"], "same");
        assert_eq!(items[0]["ok"], true);
        assert_eq!(super::open_for_dir(&tmp.center, "same").unwrap(), items);
    }

    #[test]
    fn first_machine_lookup_drops_a_snapshot_for_a_different_main() {
        let tmp = TempRepo::new("stale-main");
        tmp.center.seed_attached_snap(
            "outdated".into(),
            vec![serde_json::json!({"ok":true,"dir":{"id":"same"}})],
        );
        assert!(tmp.center.cached_open_for_dir("same").is_none());
    }

    #[test]
    fn verify_dir_identity_checks_center_worktree_link_id_and_missing_id() {
        let tmp = TempRepo::new("verify");
        let other = TempRepo::new("other");
        let (wt, gd) = tmp.add_worktree("w1");

        // Plain untracked worktree is not identified and never modified.
        assert_eq!(tracked_identity(&gd), None);
        assert!(matches!(
            WorkDir::open_if_free_matching(
                &tmp.center,
                wt.clone(),
                gd.clone(),
                &DirIdentity("any".into()),
            )
            .unwrap(),
            TryOpenChecked::IdentityMismatch
        ));
        assert!(
            !gd.join(LOCK).exists(),
            "precheck must not create lock in plain dir"
        );
        assert!(!gd.join(DIR_ID).exists());

        // Enlisted worktree matches its own center, root/gitdir, and ID.
        fs::write(gd.join(DIR_ID), "id-1\n").unwrap();
        let expected = tracked_identity(&gd).unwrap();
        assert_eq!(expected, DirIdentity("id-1".into()));
        assert!(worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));

        // Different center is rejected.
        assert!(!worktree::verify_dir_identity(
            &other.center,
            &wt,
            &gd,
            &expected
        ));

        // Tampered `commondir` pointing to another center is rejected.
        let orig_common = fs::read_to_string(gd.join("commondir")).unwrap();
        fs::write(
            gd.join("commondir"),
            format!("{}\n", other.center.git.common.display()),
        )
        .unwrap();
        assert!(!worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));
        fs::write(gd.join("commondir"), orig_common).unwrap();
        assert!(worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));

        // Swapped ID is rejected.
        fs::write(gd.join(DIR_ID), "id-2\n").unwrap();
        assert!(!worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));

        // A state file without an id is not a tracked worktree.
        fs::remove_file(gd.join(DIR_ID)).unwrap();
        fs::write(gd.join(STATE), "{}\n").unwrap();
        assert_eq!(tracked_identity(&gd), None);
        assert!(!worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));
        assert!(!gd.join(DIR_ID).exists());
        fs::remove_file(gd.join(STATE)).unwrap();

        // Moving the worktree invalidates the old root pairing even with the same ID.
        fs::write(gd.join(DIR_ID), "id-1\n").unwrap();
        let moved = tmp.root.join("w1-moved");
        run_git(
            &tmp.root,
            &tmp.repo,
            &[
                "worktree",
                "move",
                wt.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        assert!(!worktree::verify_dir_identity(
            &tmp.center,
            &wt,
            &gd,
            &expected
        ));
        assert!(worktree::verify_dir_identity(
            &tmp.center,
            &moved,
            &gd,
            &expected
        ));
    }
}
