//! Holds on a work directory (`aigit hold`): main is not brought in while
//! one lasts (docs/core/workdir.md; docs/core/acceptance/README.md #181).
use crate::common::{Lab, landed};
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

// 181. `aigit hold <k> [--for <秒>]` 占着一个目录：占着时主干的新内容不自动并进来，几个 key 可以
//      同时占、各放各的；`--release <k>` 放开、到时自动放开之后照常并进来。`--list`（或不带参数）只看不占。
#[test]
fn a_held_directory_is_left_alone_until_let_go() {
    let lab = Lab::new("hold");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let held = lab.ok(&w2, &["hold", "bg", "--for", "600"]);
    assert_eq!(held["held"], true, "{held}");
    assert_eq!(held["holds"][0]["key"], "bg", "{held}");
    lab.ok(&w2, &["hold", "build", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "held: not brought in");

    lab.ok(&w2, &["hold", "--release", "bg"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["holds"].as_array().unwrap().len(), 1, "{listed}");
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "the other key still holds");

    // Run out: as good as let go.
    lab.ok(&w2, &["hold", "build", "--for", "0"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["held"], false, "{listed}");
    lab.set_line(&w1, "f.txt", 4, "four");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main(), "brought in once let go");
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");

    let bad = lab.run(&w2, &["hold", "a/b"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    let old_flag = lab.run(&w2, &["hold", "--key", "bg"], &[], None);
    assert_ne!(
        old_flag.code, 0,
        "removed --key flag must be rejected: {}",
        old_flag.out
    );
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
fn a_late_hold_cannot_write_to_a_replacement_git_dir() {
    let lab = Lab::new("hold-replaced");
    let wt = lab.connect("worker");
    let gitdir = lab.data().parent().unwrap().join("worktrees/worker");
    let original = lab.root.join("original-gitdir");
    let gate = lab.root.join("before-lock");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("hold_before_lock={}", gate.display());
    std::thread::scope(|scope| {
        let child = scope.spawn(|| {
            lab.run(
                &wt,
                &["hold", "late"],
                &[("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("hold located the worktree", || {
            gate.join("reached").exists()
        });
        std::fs::rename(&gitdir, &original).unwrap();
        std::fs::create_dir(&gitdir).unwrap();
        std::fs::write(gate.join("go"), "").unwrap();
        let res = child.join().unwrap();
        assert_eq!(res.json["error"], "not_a_workdir", "{}", res.out);
        assert!(!gitdir.join("aigit-hold").exists());
        std::fs::remove_dir_all(&gitdir).unwrap();
        std::fs::rename(original, gitdir).unwrap();
    });
}

#[test]
fn expired_hold_cleanup_cannot_erase_a_renewed_key() {
    let lab = Lab::new("hold-renewal");
    let wt = lab.connect("worker");
    let holds = lab
        .data()
        .parent()
        .unwrap()
        .join("worktrees/worker/aigit-hold");
    std::fs::create_dir_all(&holds).unwrap();
    std::fs::write(holds.join("building"), "1").unwrap();
    let gate = lab.root.join("before-cleanup");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("hold_before_cleanup={}", gate.display());
    std::thread::scope(|scope| {
        let listing = scope.spawn(|| {
            lab.run(
                &wt,
                &["hold", "--list"],
                &[("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("listing found an expired hold", || {
            gate.join("reached").exists()
        });
        assert_eq!(lab.ok(&wt, &["hold", "building"])["held"], true);
        std::fs::write(gate.join("go"), "").unwrap();
        assert_eq!(listing.join().unwrap().code, 0);
    });
    assert_eq!(lab.ok(&wt, &["hold", "--list"])["held"], true);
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
            "land must not create aigit-wait.lock"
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
    // Backdate `.stale.222` so hold::current() cleans it up on every Unix.
    let modified = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();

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

#[test]
fn last_hold_release_publish_catch_up_follows_without_new_landing() {
    for combined_release in [false, true] {
        let lab = Lab::new("hold-last-catch-up");
        let a = lab.connect("a");
        let b = lab.connect("b");
        let c = lab.connect("c");
        let start = lab.main();

        // A holds two keys; C also holds one so we verify releasing A does not disturb C.
        lab.quiet(&a, &["hold", "h1", "--for", "600"]);
        lab.quiet(&a, &["hold", "h2", "--for", "600"]);
        lab.quiet(&c, &["hold", "other", "--for", "600"]);

        // B lands f=peer; A and C observe M1 but retain their own holds.
        lab.set_line(&b, "f.txt", 2, "peer");
        land(&lab, &b);
        let m1 = lab.main();
        assert_ne!(m1, start);
        assert_eq!(
            head(&lab, &a),
            start,
            "held A must not follow during spread"
        );
        assert_eq!(
            head(&lab, &c),
            start,
            "held C must not follow during spread"
        );

        // Releasing only the first hold must NOT follow A yet.
        let r1 = if combined_release {
            lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"])
        } else {
            lab.quiet(&a, &["hold", "--release", "h1"]);
            lab.quiet(&a, &["publish", "--catch-up"])
        };
        assert_eq!(head(&lab, &a), start, "second hold still active: {r1}");
        assert_eq!(lab.line(&a, "f.txt", 2), "2");
        assert_eq!(r1["behind"], true, "{r1}");

        // Releasing the last hold and crossing `publish --catch-up` with NO later
        // landing must bring A up to M1 while leaving held C untouched.
        let r2 = if combined_release {
            lab.quiet(&a, &["publish", "--release-hold", "h2", "--catch-up"])
        } else {
            lab.quiet(&a, &["hold", "--release", "h2"]);
            lab.quiet(&a, &["publish", "--catch-up"])
        };
        assert_eq!(head(&lab, &a), m1, "A must catch up after last hold: {r2}");
        assert_eq!(r2["base"], m1, "{r2}");
        assert_eq!(r2["behind"], false, "{r2}");
        assert_eq!(r2["caught_up_from"], start, "{r2}");
        assert_eq!(r2["caught_up_to"], m1, "{r2}");
        assert!(
            r2["published"].is_null(),
            "clean dir publishes nothing: {r2}"
        );
        assert_eq!(lab.line(&a, "f.txt", 2), "peer");
        assert_eq!(
            head(&lab, &c),
            start,
            "unrelated held C must stay untouched"
        );
        assert_eq!(lab.main(), m1, "no third commit on main");
    }
}

#[test]
fn peer_catch_up_keeps_local_version_and_advances_disjoint_edit() {
    let lab = Lab::new("hold-peer-keep-ver");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let start = lab.main();
    lab.quiet(&a, &["hold", "h1", "--for", "600"]);
    lab.quiet(&a, &["hold", "h2", "--for", "600"]);

    lab.set_line(&b, "f.txt", 2, "peer");
    land(&lab, &b);
    let m1 = lab.main();

    lab.write(&a, "g.txt", "mine-v1\n");
    let r1 = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert!(
        r1["published"].is_string(),
        "must still publish while held: {r1}"
    );
    assert_eq!(head(&lab, &a), start, "still held by h2: {r1}");
    assert_eq!(lab.line(&a, "f.txt", 2), "2");

    lab.write(&a, "g.txt", "mine-v2\n");
    let r2 = lab.quiet(&a, &["publish", "--release-hold", "h2", "--catch-up"]);
    let v2 = r2["published"]
        .as_str()
        .expect("local version published")
        .to_string();
    let cid = r2["status"]["change"]["id"]
        .as_str()
        .expect("change id")
        .to_string();
    assert_eq!(head(&lab, &a), m1, "A must catch up to M1: {r2}");
    assert_eq!(r2["base"], m1, "{r2}");
    assert_eq!(r2["behind"], false, "{r2}");
    assert_eq!(r2["caught_up_from"], start, "{r2}");
    assert_eq!(r2["caught_up_to"], m1, "{r2}");
    assert_eq!(lab.line(&a, "f.txt", 2), "peer");
    assert_eq!(lab.read(&a, "g.txt"), "mine-v2\n");
    // The published version itself is A's local version (based on `start`, never swapped).
    assert_eq!(r2["status"]["version"]["commit"], v2, "{r2}");
    assert_eq!(r2["status"]["version"]["base"], start, "{r2}");
    assert_eq!(lab.git(&a, &["show", &format!("{v2}:g.txt")]), "mine-v2");
    assert_eq!(
        lab.git(&a, &["show", &format!("{v2}:f.txt")])
            .lines()
            .nth(1),
        Some("2")
    );
    // Enqueuing that exact published version lands cleanly on top of M1.
    let enq = lab.request(serde_json::json!({"op": "enqueue", "change": cid, "version": v2}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "peer");
    assert_eq!(lab.on_main("g.txt"), "mine-v2");
}

#[test]
fn peer_catch_up_conflict_and_same_file_block_do_not_swallow_publish() {
    let lab = Lab::new("hold-peer-conflict");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let m0 = lab.main();

    // (a) True conflict on f.txt line 2: catch-up is blocked, but publish still succeeds.
    lab.quiet(&a, &["hold", "h1", "--for", "600"]);
    lab.set_line(&b, "f.txt", 2, "peer-conflict");
    land(&lab, &b);
    let m1 = lab.main();
    lab.set_line(&a, "f.txt", 2, "mine-conflict");
    let rc = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    let vc = rc["published"]
        .as_str()
        .expect("conflict must not swallow publish");
    assert_eq!(
        head(&lab, &a),
        m0,
        "conflicting catch-up must not move HEAD: {rc}"
    );
    assert_eq!(rc["behind"], true, "{rc}");
    assert_eq!(rc["catch_up_blocked"], serde_json::json!(["f.txt"]), "{rc}");
    assert_eq!(rc["catch_up_blocked_conflict"], true, "{rc}");
    assert_eq!(lab.line(&a, "f.txt", 2), "mine-conflict");
    assert_eq!(
        lab.git(&a, &["show", &format!("{vc}:f.txt")])
            .lines()
            .nth(1),
        Some("mine-conflict")
    );
    assert_eq!(
        rc["status"]["conflicts"][0]["paths"],
        serde_json::json!(["f.txt"]),
        "{rc}"
    );

    // (b) Same-file disjoint edit (f.txt line 8 vs peer's line 2): auto catch-up steps aside,
    // publish succeeds, and the published version still lands cleanly by line merge.
    lab.set_line(&a, "f.txt", 2, "peer-conflict");
    lab.quiet(&a, &["sync"]);
    lab.quiet(&b, &["sync"]);
    assert_eq!(lab.main(), m1);
    lab.quiet(&a, &["hold", "h1", "--for", "600"]);
    lab.set_line(&b, "f.txt", 2, "peer-disjoint");
    land(&lab, &b);
    lab.set_line(&a, "f.txt", 8, "mine-line8");
    let rd = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    let vd = rd["published"]
        .as_str()
        .expect("same-file block must not swallow publish");
    let cid_d = rd["status"]["change"]["id"].as_str().unwrap();
    assert_eq!(
        head(&lab, &a),
        m1,
        "same-file local edit must stay untouched: {rd}"
    );
    assert_eq!(rd["catch_up_blocked"], serde_json::json!(["f.txt"]), "{rd}");
    assert_eq!(rd["catch_up_blocked_conflict"], false, "{rd}");
    assert_eq!(lab.line(&a, "f.txt", 2), "peer-conflict");
    assert_eq!(lab.line(&a, "f.txt", 8), "mine-line8");
    let enq_d = lab.request(serde_json::json!({"op": "enqueue", "change": cid_d, "version": vd}));
    assert_eq!(enq_d.code, 0, "{}", enq_d.out);
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "peer-disjoint");
    assert_eq!(lab.main_line("f.txt", 8), "mine-line8");
}
