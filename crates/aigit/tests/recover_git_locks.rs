use crate::common::Lab;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const NR: (&str, &str) = ("AIGIT_NO_RUNNER", "1");

fn interrupted(main_checkout: bool) -> (Lab, PathBuf, PathBuf, String) {
    let lab = Lab::new("git-lock-recovery");
    lab.no_follow();
    let peer = lab.connect("peer");
    let target = if main_checkout {
        lab.repo()
    } else {
        lab.connect("target")
    };
    lab.write(&peer, "f.txt", "incoming text\n");
    lab.quiet(&peer, &["land"]);
    let from = lab.git(&target, &["rev-parse", "HEAD"]);
    if main_checkout {
        lab.git(&target, &["config", "aigit.follow", "true"]);
    }
    let command = if main_checkout { "status" } else { "sync" };
    let crash = lab.run(
        &target,
        &[command],
        &[NR, ("AIGIT_FAILPOINT", "ref_recorded")],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    let gitdir = PathBuf::from(lab.git(&target, &["rev-parse", "--absolute-git-dir"]));
    (lab, target, gitdir, from)
}

fn assert_locks(list: &Value, paths: &[PathBuf]) {
    for path in paths {
        let expected = fs::canonicalize(path).unwrap();
        let lock = list
            .as_array()
            .and_then(|locks| {
                locks.iter().find(|lock| {
                    lock["path"]
                        .as_str()
                        .and_then(|p| fs::canonicalize(p).ok())
                        .as_ref()
                        == Some(&expected)
                })
            })
            .unwrap_or_else(|| panic!("missing {} in {list}", path.display()));
        assert!(lock["age_seconds"].is_u64(), "{lock}");
        assert_eq!(lock["owner"], "unknown", "{lock}");
    }
}

fn check_recovery(lab: &Lab, target: &Path, from: &str, paths: &[PathBuf]) {
    let status = lab.quiet(target, &["status", "--no-plugins"]);
    assert_locks(&status["git_locks"], paths);
    let said = lab.text(target, &["status", "--no-plugins"]);
    assert!(said.contains("确认"), "{said}");
    let bytes: Vec<_> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    for _ in 0..2 {
        let r = lab.run(target, &["sync"], &[NR], None);
        assert_ne!(r.code, 0, "{} {}", r.out, r.err);
        assert_locks(&r.json["data"]["git_locks"], paths);
        assert_eq!(lab.git(target, &["rev-parse", "HEAD"]), from);
        assert_eq!(lab.git(target, &["show", ":f.txt"]), "incoming text");
        assert_eq!(lab.read(target, "f.txt"), "incoming text\n");
        for (path, expected) in paths.iter().zip(&bytes) {
            assert_eq!(&fs::read(path).unwrap(), expected);
        }
    }
    for path in paths {
        fs::remove_file(path).unwrap();
    }
    lab.quiet(target, &["sync"]);
    assert_eq!(lab.git(target, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(target), "");
    assert_eq!(lab.read(target, "f.txt"), "incoming text\n");
    let status = lab.quiet(target, &["status", "--no-plugins"]);
    assert_eq!(status["git_locks"], serde_json::json!([]));
}

#[test]
fn reports_leftover_locks_in_linked_and_main_checkouts() {
    for main_checkout in [false, true] {
        let (lab, target, gitdir, from) = interrupted(main_checkout);
        let branch = lab.git(&target, &["symbolic-ref", "HEAD"]);
        let common = lab.repo().join(".git");
        let paths = [
            gitdir.join("HEAD.lock"),
            common.join(format!("{branch}.lock")),
            gitdir.join("index.lock"),
            common.join("packed-refs.lock"),
        ];
        for (path, bytes) in paths.iter().zip([
            String::new(),
            format!("{}\n", lab.main()),
            "index".into(),
            "packed".into(),
        ]) {
            fs::write(path, bytes).unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
                .unwrap();
        }
        let status = lab.quiet(&target, &["status", "--no-plugins"]);
        for lock in status["git_locks"].as_array().unwrap() {
            assert!(lock["age_seconds"].as_u64().unwrap() >= 3600, "{lock}");
        }
        check_recovery(&lab, &target, &from, &paths);
    }
}

#[test]
fn status_points_to_sync_for_aigit_own_index_lock() {
    let lab = Lab::new("own-index-lock-diagnosis");
    let target = lab.connect("target");
    let gitdir = PathBuf::from(lab.git(&target, &["rev-parse", "--absolute-git-dir"]));
    let witness = gitdir.join("aigit-index.owner");
    let lock = gitdir.join("index.lock");
    fs::write(&witness, "").unwrap();
    fs::hard_link(&witness, &lock).unwrap();

    let status = lab.quiet(&target, &["status", "--no-plugins"]);
    let locks = status["git_locks"].as_array().unwrap();
    assert_eq!(locks.len(), 1, "{status}");
    assert_eq!(locks[0]["owner"], "aigit", "{status}");
    assert_eq!(locks[0]["action"], "retry_sync", "{status}");
    assert!(witness.exists() && lock.exists());
    lab.quiet(&target, &["sync"]);
    assert!(!witness.exists() && !lock.exists());
}

#[cfg(unix)]
#[test]
fn killed_git_leaves_both_prepared_ref_locks() {
    let (lab, target, gitdir, from) = interrupted(false);
    let branch = lab.git(&target, &["symbolic-ref", "HEAD"]);
    let common = lab.repo().join(".git");
    let hook = common.join("hooks/reference-transaction");
    crate::common::write_exec(
        &hook,
        "#!/bin/sh\n[ \"$1\" = prepared ] || exit 0\nkill -KILL \"$PPID\"\n",
    );
    let git = lab
        .command("git", &target)
        .args(["update-ref", "--no-deref", &branch, &lab.main(), &from])
        .status()
        .unwrap();
    assert!(!git.success());
    fs::remove_file(hook).unwrap();
    let head = gitdir.join("HEAD.lock");
    let branch = common.join(format!("{branch}.lock"));
    assert_eq!(fs::metadata(&head).unwrap().len(), 0);
    assert_eq!(
        fs::read_to_string(&branch).unwrap(),
        format!("{}\n", lab.main())
    );
    check_recovery(&lab, &target, &from, &[head, branch]);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn private_indexes_wait_for_the_group_even_if_the_parent_pid_is_reused() {
    use aigit_core::platform::{
        install_entrypoint, own_group, process_group_gone, process_group_scope,
    };
    use std::process::{Command, Stdio};

    let lab = Lab::new("private-index-lock-recovery");
    let target = lab.connect("target");
    let gitdir = PathBuf::from(lab.git(&target, &["rev-parse", "--absolute-git-dir"]));
    let mut command = Command::new("cat");
    command.stdin(Stdio::piped()).stdout(Stdio::null());
    own_group(&mut command);
    let mut survivor = command.spawn().unwrap();
    let group = survivor.id();
    let pid = std::process::id();
    let scope = process_group_scope().unwrap();
    let owner = format!("{pid}.g{group}.{scope}.0123456789abcdef0123456789abcdef.0");
    let paths = ["tmp", "edit"].map(|kind| gitdir.join(format!("aigit-index.{kind}.{owner}")));
    let locks = ["tmp", "edit"].map(|kind| gitdir.join(format!("aigit-index.{kind}.{owner}.lock")));
    let git_pid_file = gitdir.join(format!("aigit-index.tmp.{owner}~pid.lock"));
    let legacy = gitdir.join("aigit-index.tmp.999999999.lock");
    let other_scope = gitdir.join(format!(
        "aigit-index.tmp.{pid}.g{group}.foreign.0123456789abcdef0123456789abcdef.0.lock"
    ));
    let symlink = gitdir.join(format!("aigit-index.tmp.{owner}0.lock"));
    install_entrypoint(&target.join("f.txt"), &symlink).unwrap();
    let scratch: Vec<_> = paths.iter().chain(&locks).chain([&git_pid_file]).collect();
    for path in scratch.iter().copied().chain([&legacy, &other_scope]) {
        fs::write(path, "private scratch").unwrap();
    }
    lab.quiet(&target, &["sync"]);
    let retained = scratch.iter().all(|path| path.exists());
    survivor.kill().unwrap();
    survivor.wait().unwrap();
    assert!(retained, "a surviving child may still use the files");
    assert!(process_group_gone(group));
    lab.quiet(&target, &["status", "--no-plugins"]);
    assert!(scratch.iter().all(|path| path.exists()));
    lab.quiet(&target, &["sync"]);
    assert!(scratch.iter().all(|path| !path.exists()));
    assert!(legacy.exists());
    assert!(other_scope.exists());
    assert!(symlink.is_symlink());
}
