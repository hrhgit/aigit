//! Filesystem and lock races in the agent's per-directory cleanup.

use aigit_agent::core::state::{self, DirState, prune_missing};
use aigit_plugin_kit::fsutil;
use aigit_test_kit::TestRepo;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

fn repo() -> TestRepo {
    let repo = TestRepo::scratch("aigit-agent", "prune");
    let home = state::home(&repo.data_dir());
    fs::create_dir_all(home.join("dirs")).unwrap();
    fs::create_dir_all(home.join("reads")).unwrap();
    fs::write(repo.repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    repo
}

struct Files {
    state: PathBuf,
    dir_lock: PathBuf,
    wake_lock: PathBuf,
    seen: PathBuf,
    log: PathBuf,
}

impl Files {
    fn seed(repo: &TestRepo, dir: &Path) -> Self {
        let data = repo.data_dir();
        let dir = dir.to_str().unwrap();
        let state = state::state_path(&data, dir);
        let files = Self {
            dir_lock: state.with_extension("lock"),
            wake_lock: state.with_extension("wake.lock"),
            seen: state.with_extension("seen.json"),
            log: state::home(&data).join(format!("reads/{}.log", state::key(dir))),
            state,
        };
        for path in files.aux() {
            fs::write(path, b"original").unwrap();
        }
        files
    }

    fn aux(&self) -> [&Path; 4] {
        [&self.dir_lock, &self.wake_lock, &self.seen, &self.log]
    }

    fn assert_kept(&self) {
        for path in self.aux() {
            assert_eq!(
                fs::read(path).unwrap_or_else(|e| panic!("{path:?}: {e}")),
                b"original"
            );
        }
    }

    fn assert_removed(&self) {
        for path in self.aux().into_iter().chain([self.state.as_path()]) {
            assert_eq!(
                fs::symlink_metadata(path).unwrap_err().kind(),
                ErrorKind::NotFound,
                "{path:?}"
            );
        }
    }
}

fn valid(dir: &Path) -> Vec<u8> {
    serde_json::to_vec(&DirState::fresh(dir.to_str().unwrap())).unwrap()
}

#[test]
fn unreadable_state_is_not_an_orphan_and_can_be_pruned_after_repair() {
    let repo = repo();
    let dir = repo.root.join("gone");
    let files = Files::seed(&repo, &dir);
    fs::create_dir(&files.state).unwrap();
    assert!(state::read_path(&files.state, None).is_err());
    assert!(prune_missing(&repo.data_dir(), None).is_empty());
    assert!(files.state.is_dir());
    files.assert_kept();

    fs::remove_dir(&files.state).unwrap();
    fs::write(&files.state, valid(&dir)).unwrap();
    prune_missing(&repo.data_dir(), None);
    files.assert_removed();
}

#[cfg(unix)]
#[test]
fn on_event_reports_a_state_read_error_and_preserves_the_key() {
    let repo = repo();
    let files = Files::seed(&repo, &repo.root.join("gone"));
    std::os::unix::fs::symlink(&files.state, &files.state).unwrap();
    assert_ne!(
        fs::read(&files.state).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    let result = repo.exec(
        aigit_test_kit::cargo_bin!("aigit-agent"),
        &repo.repo.join(".git"),
        &["on-event"],
        &[],
        Some(br#"{"seq":1,"kind":"main_advanced","to":"abc"}"#),
    );
    assert_eq!(result.code, 0, "{result:?}");
    let key = files.state.file_stem().unwrap().to_str().unwrap();
    assert!(result.err.contains(key), "{result:?}");
    assert_eq!(fs::read_link(&files.state).unwrap(), files.state);
    files.assert_kept();
}

#[test]
fn directory_probe_errors_preserve_both_valid_and_damaged_state() {
    let repo = repo();
    let parent = repo.root.join("blocked");
    fs::write(&parent, b"file").unwrap();
    let dir = parent.join("work");
    assert_eq!(
        fs::metadata(&dir).unwrap_err().kind(),
        ErrorKind::NotADirectory
    );
    let files = Files::seed(&repo, &dir);
    let damaged = serde_json::json!({"format": state::FORMAT, "dir": dir, "session": 42});
    for bytes in [valid(&dir), serde_json::to_vec(&damaged).unwrap()] {
        fs::write(&files.state, &bytes).unwrap();
        assert!(prune_missing(&repo.data_dir(), None).is_empty());
        assert_eq!(fs::read(&files.state).unwrap(), bytes);
        files.assert_kept();
    }
    fs::remove_file(parent).unwrap();
    prune_missing(&repo.data_dir(), None);
    files.assert_removed();
}

#[test]
fn incomplete_worktree_inventory_protects_orphans_and_pathless_corruption() {
    let repo = repo();
    let work = repo.root.join("work");
    fs::create_dir(&work).unwrap();
    let live = Files::seed(&repo, &work);
    let damaged = Files::seed(&repo, &repo.root.join("unknown"));
    fs::write(&damaged.state, b"{broken").unwrap();
    let meta = repo.repo.join(".git/worktrees/work");
    fs::create_dir_all(&meta).unwrap();
    let gitdir = meta.join("gitdir");
    let check = || {
        prune_missing(&repo.data_dir(), None);
        live.assert_kept();
        damaged.assert_kept();
        assert_eq!(fs::read(&damaged.state).unwrap(), b"{broken");
    };
    check();
    fs::create_dir(&gitdir).unwrap();
    check();
    fs::remove_dir(&gitdir).unwrap();
    fs::write(&gitdir, b"\n").unwrap();
    check();
    fs::write(&gitdir, work.join(".git").to_str().unwrap()).unwrap();
    prune_missing(&repo.data_dir(), None);
    live.assert_kept();
    damaged.assert_removed();
}

#[test]
fn a_busy_directory_or_wake_lock_defers_cleanup_until_the_next_pass() {
    let repo = repo();
    let dir = repo.root.join("gone");
    let files = Files::seed(&repo, &dir);
    let bytes = valid(&dir);
    fs::write(&files.state, &bytes).unwrap();
    for path in [&files.dir_lock, &files.wake_lock] {
        let held = fsutil::try_lock_exclusive_checked(path).unwrap().unwrap();
        prune_missing(&repo.data_dir(), None);
        assert!(fsutil::try_lock_exclusive_checked(path).unwrap().is_none());
        drop(held);
        files.assert_kept();
        assert_eq!(fs::read(&files.state).unwrap(), bytes);
    }
    prune_missing(&repo.data_dir(), None);
    files.assert_removed();
}

#[test]
fn failed_auxiliary_scan_keeps_files_and_still_returns_live_directories() {
    let repo = repo();
    let data = repo.data_dir();
    let live = Files::seed(&repo, &repo.repo);
    fs::write(&live.state, valid(&repo.repo)).unwrap();
    let gone = repo.root.join("gone");
    let dead = Files::seed(&repo, &gone);
    fs::write(&dead.state, valid(&gone)).unwrap();
    let reads = state::home(&data).join("reads");
    let saved = repo.root.join("saved");
    fs::rename(&reads, &saved).unwrap();
    fs::write(&reads, b"blocked").unwrap();
    assert!(fs::read_dir(&reads).is_err());
    let states = prune_missing(&data, None);
    fs::remove_file(&reads).unwrap();
    fs::rename(saved, reads).unwrap();

    assert_eq!(states.len(), 1);
    assert_eq!(Path::new(&states[0].dir), repo.repo);
    assert_eq!(fs::read(&dead.state).unwrap(), valid(&gone));
    dead.assert_kept();
    prune_missing(&data, None);
    dead.assert_removed();
    live.assert_kept();
}

#[test]
fn pathless_corruption_in_current_worktree_is_left_for_its_hook() {
    let repo = repo();
    let files = Files::seed(&repo, &repo.repo);
    fs::write(&files.state, b"{broken").unwrap();
    let key = state::key(repo.repo.to_str().unwrap());
    prune_missing(&repo.data_dir(), Some(&key));
    assert_eq!(fs::read(&files.state).unwrap(), b"{broken");
    files.assert_kept();

    prune_missing(&repo.data_dir(), None);
    assert!(!files.state.try_exists().unwrap());
    assert!(!files.seen.try_exists().unwrap());
    assert!(!files.log.try_exists().unwrap());
    assert_eq!(fs::read(&files.dir_lock).unwrap(), b"original");
    assert_eq!(fs::read(&files.wake_lock).unwrap(), b"original");
}

#[test]
fn orphan_cleanup_respects_locks_and_only_removes_its_own_temps() {
    let repo = repo();
    let files = Files::seed(&repo, &repo.root.join("gone"));
    let temps = [state::temp_path(&files.seen), state::temp_path(&files.log)];
    let unrelated = files.state.with_file_name("unrelated.json.1.0.tmp");
    for path in temps.iter().chain([&unrelated]) {
        fs::write(path, b"partial").unwrap();
    }
    let writer = fsutil::lock_exclusive_checked(&files.dir_lock).unwrap();
    prune_missing(&repo.data_dir(), None);
    drop(writer);
    files.assert_kept();
    assert!(temps.iter().all(|path| path.is_file()));
    prune_missing(&repo.data_dir(), None);
    files.assert_removed();
    assert!(temps.iter().all(|path| !path.try_exists().unwrap()));
    assert_eq!(fs::read(unrelated).unwrap(), b"partial");
}
