//! Holds on a work directory (`aigit hold`): main is not brought in while
//! one lasts (docs/core/workdir.md; docs/core/acceptance.md #181).
mod common;
use common::{Lab, landed};
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

// 181. `aigit hold --key <k> --for <秒>` 占着一个目录：占着时主干的新内容不自动并进来，几个 key 可以
//      同时占、各放各的；`--release` 放开、到时自动放开之后照常并进来。`--list` 只看不占。
#[test]
fn a_held_directory_is_left_alone_until_let_go() {
    let lab = Lab::new("hold");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let held = lab.ok(&w2, &["hold", "--key", "bg", "--for", "600"]);
    assert_eq!(held["held"], true, "{held}");
    assert_eq!(held["holds"][0]["key"], "bg", "{held}");
    lab.ok(&w2, &["hold", "--key", "build", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "held: not brought in");

    lab.ok(&w2, &["hold", "--key", "bg", "--release"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["holds"].as_array().unwrap().len(), 1, "{listed}");
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "the other key still holds");

    // Run out: as good as let go.
    lab.ok(&w2, &["hold", "--key", "build", "--for", "0"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["held"], false, "{listed}");
    lab.set_line(&w1, "f.txt", 4, "four");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main(), "brought in once let go");
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");

    let bad = lab.run(&w2, &["hold", "--key", "a/b"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

#[test]
fn hold_without_args_lists_without_writing_and_positional_forms_work() {
    let lab = Lab::new("hold-pos");
    let w2 = lab.connect("w2");
    let gitdir = lab.data().parent().unwrap().join("worktrees").join("w2");
    let hold_dir = gitdir.join("aigit-hold");
    assert!(!hold_dir.exists());

    // Bare `aigit hold` lists holds and writes nothing.
    let empty = lab.ok(&w2, &["hold"]);
    assert_eq!(empty["held"], false, "{empty}");
    assert_eq!(empty["holds"].as_array().unwrap().len(), 0, "{empty}");
    assert!(
        !hold_dir.exists(),
        "bare `aigit hold` must not create aigit-hold dir"
    );

    // Positional `<key>` acquires for default 600s.
    let acquired = lab.ok(&w2, &["hold", "mykey"]);
    assert_eq!(acquired["held"], true, "{acquired}");
    assert_eq!(acquired["holds"][0]["key"], "mykey", "{acquired}");
    let left = acquired["holds"][0]["left"].as_i64().unwrap();
    assert!(left > 500 && left <= 600, "{acquired}");

    // Bare `aigit hold` sees it.
    let seen = lab.ok(&w2, &["hold"]);
    assert_eq!(seen["held"], true, "{seen}");
    assert_eq!(seen["holds"][0]["key"], "mykey", "{seen}");

    // `--release <key>` releases it.
    let released = lab.ok(&w2, &["hold", "--release", "mykey"]);
    assert_eq!(released["held"], false, "{released}");
    assert_eq!(lab.ok(&w2, &["hold"])["held"], false);

    // `--for` or `--release` without a key is rejected as `usage`.
    let no_key_for = lab.run(&w2, &["hold", "--for", "30"], &[], None);
    assert_ne!(no_key_for.code, 0, "{}", no_key_for.out);
    assert_eq!(no_key_for.json["error"], "usage", "{}", no_key_for.out);
    let no_key_rel = lab.run(&w2, &["hold", "--release"], &[], None);
    assert_ne!(no_key_rel.code, 0, "{}", no_key_rel.out);
    assert_eq!(no_key_rel.json["error"], "usage", "{}", no_key_rel.out);
}

#[test]
fn hold_works_without_center_or_database() {
    let lab = Lab::empty("hold-no-center");
    let repo = lab.repo();
    std::fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "hello\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.join(".git").join("aigit").exists());

    let h = lab.ok(&repo, &["hold", "bg", "--for", "60"]);
    assert_eq!(h["held"], true, "{h}");
    assert_eq!(h["holds"][0]["key"], "bg", "{h}");
    let l = lab.ok(&repo, &["hold"]);
    assert_eq!(l["held"], true, "{l}");
    let r = lab.ok(&repo, &["hold", "--release", "bg"]);
    assert_eq!(r["held"], false, "{r}");
    assert!(
        !repo.join(".git").join("aigit").exists(),
        "aigit hold must not open or create .git/aigit"
    );
}

#[test]
fn pid_hold_expires_when_process_exits_and_land_uses_pid_hold_not_wait_lock() {
    let lab = Lab::new("hold-pid");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let gitdir = lab.data().parent().unwrap().join("worktrees").join("w2");
    let hold_dir = gitdir.join("aigit-hold");
    std::fs::create_dir_all(&hold_dir).unwrap();

    // 1. Live PID hold stays active until the process exits.
    let mut sleeper = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = sleeper.id();
    let pid_file = hold_dir.join("worker");
    std::fs::write(&pid_file, format!("pid:{pid}")).unwrap();

    let live = lab.ok(&w2, &["hold"]);
    assert_eq!(live["held"], true, "{live}");
    assert_eq!(live["holds"][0]["key"], "worker", "{live}");
    assert_eq!(live["holds"][0]["pid"], pid, "{live}");

    let _ = sleeper.kill();
    let _ = sleeper.wait();
    let dead = lab.ok(&w2, &["hold"]);
    assert_eq!(dead["held"], false, "dead pid hold must expire: {dead}");
    assert!(!pid_file.exists(), "dead pid hold file must be removed");

    // 2. Waiting `land` writes a PID hold under `aigit-hold/` and never creates `aigit-wait.lock`.
    let gate = lab.root.join("gate-land-pid");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());
    lab.write(&w2, "mine.txt", "mine\n");
    std::thread::scope(|s| {
        let landing = s.spawn(|| {
            lab.run(
                &w2,
                &["land"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("w2 landing enqueued", || {
            !lab.quiet(&repo, &["queue", "ls", "--all"])["entries"]
                .as_array()
                .is_none_or(Vec::is_empty)
                || landing.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);
        lab.wait_until("w2 land reached work_landed", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(gate.join("reached").exists());
        assert!(
            !gitdir.join("aigit-wait.lock").exists(),
            "land must not create legacy aigit-wait.lock"
        );
        let while_waiting = lab.ok(&w2, &["hold"]);
        assert_eq!(while_waiting["held"], true, "{while_waiting}");
        assert!(
            while_waiting["holds"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |h| h["key"].as_str().is_some_and(|k| k.starts_with("land-"))
                        && h["pid"].is_u64()
                ),
            "waiting land must hold a PID hold: {while_waiting}"
        );
        std::fs::write(gate.join("go"), "").unwrap();
        assert_eq!(landing.join().unwrap().code, 0);
    });
    assert_eq!(
        lab.ok(&w2, &["hold"])["held"],
        false,
        "land must release its PID hold on completion"
    );
}

#[test]
fn legacy_wait_lock_still_blocks_spread_during_upgrade() {
    let lab = Lab::new("hold-legacy-wait");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gitdir = lab.data().parent().unwrap().join("worktrees").join("w2");

    let wait_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(gitdir.join("aigit-wait.lock"))
        .unwrap();
    wait_file.lock_shared().unwrap();

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(
        head(&lab, &w2),
        start,
        "legacy aigit-wait.lock must still block spread during upgrade"
    );

    drop(wait_file);
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
}

#[test]
fn hold_ignores_dotfiles_and_cleans_stale_temp_files() {
    let lab = Lab::new("hold-dotfiles");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let gitdir = lab.data().parent().unwrap().join("worktrees").join("w2");
    let hold_dir = gitdir.join("aigit-hold");
    std::fs::create_dir_all(&hold_dir).unwrap();

    let future = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600)
        .to_string();
    let fresh = hold_dir.join(".fresh.111");
    let stale = hold_dir.join(".stale.222");
    std::fs::write(&fresh, &future).unwrap();
    std::fs::write(&stale, &future).unwrap();
    // Backdate `.stale.222` to 2 minutes ago so hold::current() cleans it up.
    let status = std::process::Command::new("touch")
        .args(["-d", "2 minutes ago"])
        .arg(&stale)
        .status()
        .unwrap();
    assert!(status.success());

    let listed = lab.ok(&w2, &["hold"]);
    assert_eq!(
        listed["held"], false,
        "dotfiles must not count as holds: {listed}"
    );
    assert!(fresh.exists(), "fresh temp file must not be deleted");
    assert!(!stale.exists(), "temp file older than 60s must be deleted");

    // Dotfile must not block spread either.
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
}

#[test]
fn post_commit_hook_is_not_blocked_by_foreground_hold() {
    let lab = Lab::new("hold-m05-post-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Foreground hold on main checkout keeps `align`/`spread` from moving it.
    lab.quiet(&repo, &["hold", "fg", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "from-w1");
    land(&lab, &w1);
    let m1 = lab.main();
    assert_ne!(
        head(&lab, &repo),
        m1,
        "hold must block align/spread on repo"
    );

    // Plain `git commit` on main checkout under foreground hold must still run `main-hook`
    // and replay linearly onto `m1` instead of skipping as `workdir_busy`.
    lab.write(&repo, "local.txt", "local\n");
    lab.git(&repo, &["add", "local.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "local commit"]);
    let parents = lab.git(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parts: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        parts.len(),
        2,
        "must be linear single-parent commit: {parents}"
    );
    assert_eq!(
        parts[1], m1,
        "post-commit must replay onto main even under foreground hold: {parents}"
    );
}

#[test]
fn publish_release_hold_releases_hold_in_same_command() {
    let lab = Lab::new("hold-m23-pub-release");
    let w = lab.connect("w1");

    lab.quiet(&w, &["hold", "tool-1", "--for", "600"]);
    lab.quiet(&w, &["hold", "keep-me", "--for", "600"]);

    lab.set_line(&w, "f.txt", 2, "edited");
    let pub1 = lab.quiet(&w, &["publish", "--release-hold", "tool-1"]);
    assert!(pub1["published"].is_string(), "{pub1}");
    let after1 = lab.ok(&w, &["hold"]);
    let keys1: Vec<&str> = after1["holds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["key"].as_str())
        .collect();
    assert_eq!(keys1, vec!["keep-me"], "{after1}");

    // No-op publish (no edits) also releases `--release-hold`.
    lab.quiet(&w, &["publish", "--release-hold", "keep-me"]);
    assert_eq!(lab.ok(&w, &["hold"])["held"], false);
}
