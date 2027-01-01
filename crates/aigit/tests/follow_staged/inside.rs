//! Race windows specific to automatic checkout and branch updates.
use super::{head, pending_sync, races::at_pause, staged};
use std::fs;

#[test]
fn automatic_follow_keeps_the_timestamp_boundary_for_equal_length_edits() {
    let (lab, a, gd) = pending_sync("follow-racy-index");
    let repo = lab.repo();
    lab.quiet(&lab.root.join("b"), &["sync"]);
    lab.git(&repo, &["config", "core.checkStat", "minimal"]);
    lab.git(&repo, &["config", "core.trustctime", "false"]);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    crate::common::next_second();
    let result = at_pause(
        &lab,
        &repo,
        &["queue", "run"],
        "catch_up_before_finalize",
        "",
        || {
            let file = a.join("f.txt");
            let modified = file.metadata().unwrap().modified().unwrap();
            let index = gd
                .join("aigit-index")
                .metadata()
                .unwrap()
                .modified()
                .unwrap();
            let second = |t: std::time::SystemTime| {
                t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
            };
            assert!(second(modified) >= second(index));
            assert_eq!(lab.line(&a, "f.txt", 1), "peer");
            lab.set_line(&a, "f.txt", 1, "mine");
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            crate::common::next_second();
        },
    );
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.line(&a, "f.txt", 1), "mine");
    assert_eq!(
        staged(&lab, &a, "f.txt"),
        lab.git(&a, &["show", "HEAD:f.txt"])
    );
    assert_eq!(lab.git(&a, &["diff-files", "--name-only"]), "f.txt");
    assert_eq!(lab.status(&a), " M f.txt");
}

#[test]
fn automatic_follow_rechecks_the_branch_name_and_the_loose_value_under_lock() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    for mode in [
        "switch",
        "move",
        "pack",
        "pack-move",
        "busy",
        "head-busy",
        "head-switch-busy",
    ] {
        let (lab, a, gd) = pending_sync(&format!("follow-ref-{mode}"));
        let repo = lab.repo();
        lab.quiet(&lab.root.join("b"), &["sync"]);
        let branch = lab.branch(&a);
        let old = head(&lab, &a);
        let new = lab.main();
        let concurrent = lab.git(
            &a,
            &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "other"],
        );
        lab.git(&a, &["branch", "other", &old]);
        let lock = repo.join(".git").join(format!("{branch}.lock"));
        let shared = repo.join(".git/logs").join(&branch);
        let local = gd.join("logs/HEAD");
        let logs = || [fs::read(&shared).unwrap(), fs::read(&local).unwrap()];
        let mut before = logs();
        lab.git(&repo, &["config", "aigit.follow", "true"]);
        let result = at_pause(
            &lab,
            &repo,
            &["queue", "run"],
            "before_checkout_ref",
            "",
            || {
                match mode {
                    "switch" => {
                        lab.git(&a, &["symbolic-ref", "HEAD", "refs/heads/other"]);
                    }
                    "move" | "pack-move" => {
                        lab.git(&a, &["update-ref", &branch, &concurrent, &old]);
                    }
                    "busy" => fs::write(&lock, "foreign").unwrap(),
                    "head-busy" | "head-switch-busy" => {
                        if mode == "head-switch-busy" {
                            lab.git(&a, &["symbolic-ref", "HEAD", "refs/heads/other"]);
                        }
                        fs::write(gd.join("HEAD.lock"), "foreign").unwrap();
                    }
                    _ => {}
                }
                if mode.starts_with("pack") {
                    lab.git(&repo, &["pack-refs", "--all", "--prune"]);
                }
                before = logs();
            },
        );
        assert_eq!(result.code, 0, "{mode} {} {}", result.out, result.err);
        let expected = match mode {
            "pack" => &new,
            "pack-move" | "move" => &concurrent,
            _ => &old,
        };
        assert_eq!(head(&lab, &a), *expected, "{mode}");
        assert_eq!(lab.git(&a, &["rev-parse", &branch]), *expected, "{mode}");
        if mode != "pack" {
            assert_eq!(before, logs(), "{mode}");
        }
        if mode == "busy" {
            assert_eq!(fs::read(&lock).unwrap(), b"foreign");
        } else {
            assert!(!lock.exists());
        }
        if mode.starts_with("head-") {
            assert_eq!(fs::read(gd.join("HEAD.lock")).unwrap(), b"foreign");
        } else {
            assert!(!gd.join("HEAD.lock").exists());
        }
    }
}

#[test]
fn automatic_follow_recovers_each_write_boundary_once() {
    for point in [
        "merge_files",
        "index_before_install",
        "merge_index",
        "ref_recorded",
        "merge_head",
    ] {
        let (lab, a, gd) = pending_sync(&format!("follow-crash-{point}"));
        let repo = lab.repo();
        lab.quiet(&lab.root.join("b"), &["sync"]);
        lab.quiet(&repo, &["sync"]);
        let branch = lab.branch(&a);
        let old = head(&lab, &a);
        let target = lab.main();
        let logs = [repo.join(".git/logs").join(branch), gd.join("logs/HEAD")];
        let before = logs.each_ref().map(|p| fs::read_to_string(p).unwrap());
        lab.git(&repo, &["config", "aigit.follow", "true"]);
        let crash = lab.run(
            &repo,
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(crash.code, 86, "{point} {} {}", crash.out, crash.err);
        assert!(gd.join("aigit-apply.json").is_file(), "{point}");
        assert_eq!(lab.line(&a, "f.txt", 1), "peer", "{point}");
        assert_eq!(
            head(&lab, &a),
            if point == "merge_head" { &target } else { &old }.as_str(),
            "{point}"
        );
        for _ in 0..2 {
            lab.quiet(&repo, &["queue", "run"]);
            assert_eq!(head(&lab, &a), target, "{point}");
            assert_eq!(lab.line(&a, "f.txt", 1), "peer");
            assert_eq!(
                lab.git(&a, &["write-tree"]),
                lab.git(&a, &["rev-parse", "HEAD^{tree}"])
            );
            assert_eq!(lab.status(&a), "");
            assert!(!gd.join("aigit-apply.json").exists(), "{point}");
            for (p, original) in logs.iter().zip(&before) {
                let now = fs::read_to_string(p).unwrap();
                let change = now.strip_prefix(original).unwrap();
                assert_eq!(change.lines().count(), 1, "{point} {change}");
                assert!(
                    change.starts_with(&format!("{old} {target} ")),
                    "{point} {change}"
                );
            }
        }
    }
}

#[test]
fn automatic_follow_does_not_retry_after_writing_one_log() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let (lab, a, gd) = pending_sync("follow-one-log");
    let repo = lab.repo();
    lab.quiet(&lab.root.join("b"), &["sync"]);
    lab.quiet(&repo, &["sync"]);
    let old = head(&lab, &a);
    let target = lab.main();
    let local = gd.join("logs/HEAD");
    let shared = repo.join(".git/logs").join(lab.branch(&a));
    let previous = fs::read_to_string(&shared).unwrap();
    let untouched = fs::read(&local).unwrap();
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let ret = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_TEST_ERRORPOINT", "checkout_after_branch_log")],
        None,
    );
    assert_eq!(ret.code, 0, "{} {}", ret.out, ret.err);
    assert_eq!(head(&lab, &a), old);
    assert_eq!(fs::read(local).unwrap(), untouched);
    let now = fs::read_to_string(shared).unwrap();
    let added = now.strip_prefix(&previous).unwrap();
    assert_eq!(added.lines().count(), 1, "{added}");
    assert!(added.starts_with(&format!("{old} {target} ")), "{added}");
    // A changed branch log invalidates the pre-move witness. The same
    // scene could be a reset --soft. Preserve the installed files and index,
    // do not silently roll back or move a second time.
    assert_eq!(
        staged(&lab, &a, "f.txt"),
        lab.git(&a, &["show", "refs/aigit/main:f.txt"])
    );
    assert!(!gd.join("HEAD.lock").exists());
    assert!(gd.join("aigit-apply.json").is_file());
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(head(&lab, &a), old);
    let pending = lab.run(&a, &["sync"], &[], None);
    assert_eq!(pending.json["error"], "unfinished_write", "{}", pending.out);
    let preview = lab.quiet(&a, &["sync", "--recover"]);
    let code = preview["recover"]["code"].as_str().unwrap();
    let recovered = lab.quiet(&a, &["sync", "--recover", code]);
    assert_eq!(recovered["executed"], true);
    assert!(!gd.join("aigit-apply.json").exists());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    assert_eq!(head(&lab, &a), old);
}

#[test]
fn automatic_follow_undoes_only_files_it_wrote_when_a_user_creates_a_path() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    for local in ["mine\n", "same\n"] {
        let lab = crate::common::Lab::new("follow-early-stop");
        let repo = lab.repo();
        let a = lab.connect("a");
        let old = head(&lab, &a);
        let old_file = lab.read(&a, "f.txt");
        let gd = std::path::PathBuf::from(lab.git(&a, &["rev-parse", "--absolute-git-dir"]));
        lab.write(&repo, "f.txt", "first\n");
        lab.write(&repo, "z", "same\n");
        lab.quiet(&repo, &["land", "-m", "batch"]);
        let r = at_pause(
            &lab,
            &repo,
            &["queue", "run"],
            "checkout_first_file",
            "",
            || {
                assert_eq!(lab.read(&a, "f.txt"), "first\n");
                assert!(!a.join("z").exists());
                lab.write(&a, "z", local);
            },
        );
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(lab.read(&a, "z"), local);
        assert_eq!(head(&lab, &a), old);
        assert_eq!(lab.read(&a, "f.txt"), old_file);
        assert_eq!(lab.status(&a), "?? z");
        assert!(!gd.join("aigit-apply.json").exists());
        assert!(!gd.join("aigit-index.lock").exists());
    }
}

#[test]
fn automatic_follow_keeps_the_old_index_in_memory_until_an_actual_edit() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = crate::common::Lab::new("follow-deferred-copy");
    let repo = lab.repo();
    let a = lab.connect("a");
    let gd = std::path::PathBuf::from(lab.git(&a, &["rev-parse", "--absolute-git-dir"]));
    lab.write(&repo, "f.txt", "one\n");
    lab.quiet(&repo, &["land", "-m", "seed"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(head(&lab, &a), lab.main());
    let old = fs::read(gd.join("index")).unwrap();
    let private = gd.join("aigit-index");
    let tag = aigit_core::platform::file_stamp(&private).unwrap();
    lab.write(&repo, "f.txt", "two\n");
    lab.write(&repo, "z", "added\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let mut old_copy = false;
    let mut replaced = false;
    let r = at_pause(
        &lab,
        &repo,
        &["queue", "run"],
        "checkout_first_file",
        "",
        || {
            replaced = aigit_core::platform::file_stamp(&private).as_ref() != Some(&tag);
            old_copy = fs::read_dir(&gd).unwrap().flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("aigit-index.edit.")
                    && fs::read(e.path()).unwrap() == old
            });
            // A concurrent add must still be compared with the captured original.
            lab.write(&a, "local", "user staged\n");
            lab.git(&a, &["add", "local"]);
            lab.write(&a, "local", "user unstaged\n");
        },
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.git(&a, &["show", ":local"]), "user staged");
    assert_eq!(lab.read(&a, "local"), "user unstaged\n");
    assert!(!old_copy, "redundant copy of the real index");
    assert!(!replaced, "reinstalled an unchanged private index");
}
