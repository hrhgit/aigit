//! Dispatch once per target and keep independent work runnable.
use super::{before_follow_returns, head, plain_worktree, slow_follow};
use crate::common::{Lab, ReleaseGate};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn ask_main(lab: &Lab, main: &str, count: usize, env: &[(&str, &str)]) {
    let args: &[&str] = if count == 1 {
        &["request"]
    } else {
        &["request", "--stream"]
    };
    let input = "{\"protocol\":2,\"op\":\"main\"}\n".repeat(count);
    let run = lab.run(&lab.repo(), args, env, Some(&input));
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(run.out.lines().count(), count, "{}", run.out);
    for line in run.out.lines() {
        let reply: Value = serde_json::from_str(line).unwrap();
        assert_eq!(reply["main"], main, "{reply}");
    }
}

// Pause after the last branch check and after selecting the record checks.
fn pause_after_selection(lab: &Lab, gate: &Path) {
    fs::create_dir(gate).unwrap();
    let pause = format!("record_selected={}", gate.display());
    ask_main(lab, &lab.main(), 1, &[("AIGIT_TEST_PAUSE", &pause)]);
    lab.wait_until("runner selected its record checks", || {
        gate.join("reached").exists()
    });
    fs::rename(lab.data().join("queue.log"), lab.data().join("first.log")).unwrap();
}

#[test]
fn a_later_record_deadline_can_wake_during_an_earlier_check() {
    let lab = Lab::new("record-deadline");
    let first = lab.connect("first");
    let second = lab.connect("second");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let db = rusqlite::Connection::open(lab.data().join("cli/state.db")).unwrap();
    let due = |dir: &Path, checked: i64| {
        let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
        let id = fs::read_to_string(Path::new(&gitdir).join("aigit-dir-id")).unwrap();
        assert_eq!(
            db.execute(
                "UPDATE record_dir SET checked=?1 WHERE id=?2",
                rusqlite::params![checked, id.trim()],
            )
            .unwrap(),
            1
        );
    };
    due(&first, 1);
    let gate = lab.root.join("gate");
    let release = ReleaseGate(&gate);
    pause_after_selection(&lab, &gate);
    ask_main(&lab, &lab.main(), 3, &[]);
    assert!(
        !lab.data().join("queue.log").exists(),
        "same checks restarted"
    );

    due(&second, 2);
    ask_main(&lab, &lab.main(), 1, &[]);
    assert!(
        lab.data().join("queue.log").exists(),
        "new deadline swallowed"
    );
    lab.wait_until("newly due directory checked", || {
        db.query_row("SELECT min(checked) FROM record_dir", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
            > 2
    });
    drop(release);
    lab.wait_until("first runner resumed", || !gate.join("go").exists());
}

#[test]
fn a_branch_unlocked_after_the_last_probe_can_wake_again() {
    let lab = Lab::new("branch-unlocked");
    let writer = lab.connect("writer");
    lab.write(&writer, "new", "new");
    let published = lab.quiet(&writer, &["publish"]);
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("branch.lock"))
        .unwrap();
    lock.lock().unwrap();
    let enqueued = lab.request(
        json!({"op":"enqueue", "change":lab.change(&writer), "version":published["published"]}),
    );
    assert_eq!(enqueued.code, 0, "{}", enqueued.out);
    let main = lab.main();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(head(&lab, &writer), main);
    assert_ne!(lab.branch_main(), main);
    let gate = lab.root.join("gate");
    let release = ReleaseGate(&gate);
    pause_after_selection(&lab, &gate);
    drop(lock);
    ask_main(&lab, &main, 1, &[]);
    assert!(
        lab.data().join("queue.log").exists(),
        "branch unlock swallowed"
    );
    lab.wait_until("main checkout caught up", || lab.branch_main() == main);
    assert_eq!(lab.read(&lab.repo(), "new"), "new");
    drop(release);
    lab.wait_until("first runner resumed", || !gate.join("go").exists());
}

// The first background runner has selected its work but hasn't opened any
// directory yet. Every request still sees exactly the same outstanding target.
#[test]
fn repeated_queries_share_one_background_follow() {
    let lab = Lab::new("repeated-follow");
    let (writer, idle) = (lab.connect("writer"), lab.connect("idle"));
    let old = lab.main();
    lab.write(&writer, "new.txt", "new\n");
    lab.quiet(&writer, &["land", "--no-wait"]);
    let main = lab.main();
    assert_ne!(old, main);

    let gate = lab.root.join("gate");
    fs::create_dir(&gate).unwrap();
    let release = ReleaseGate(&gate);
    let pause = format!("spread_before_open={}", gate.display());
    ask_main(&lab, &main, 1, &[("AIGIT_TEST_PAUSE", &pause)]);
    lab.wait_until("first background runner selected work", || {
        gate.join("reached").exists()
    });
    // spawn_detached opens the log synchronously even if the runner ends up
    // doing no work. Renaming keeps the first runner's open file separate.
    let log = lab.data().join("queue.log");
    fs::rename(&log, lab.data().join("first.log")).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| ask_main(&lab, &main, 1, &[]));
        ask_main(&lab, &main, 5, &[]);
    });
    let duplicate = log.exists();
    let before_release = head(&lab, &idle);
    drop(release);
    lab.wait_until("paused runner resumed", || !gate.join("go").exists());
    lab.wait_followed(&idle, &main);
    assert!(!duplicate, "duplicate query started another runner");
    assert_eq!(before_release, old);
    assert_eq!(head(&lab, &idle), main);
    assert_eq!(lab.read(&idle, "new.txt"), "new\n");
}

#[test]
fn a_posted_wake_is_picked_up_locally_if_the_service_disappears() {
    let lab = Lab::new("wake-handoff");
    let (writer, idle) = (lab.connect("writer"), lab.connect("idle"));
    lab.write(&writer, "next", "next");
    lab.quiet(&writer, &["land", "--no-wait"]);
    let main = lab.main();
    let dir = lab.data().join("cli/wake-v1");
    fs::create_dir_all(&dir).unwrap();
    let ready = dir.join("ready.json");
    let owner = json!({
        "pid": std::process::id(),
        "exe": crate::common::aigit_bin(),
        "home": lab.root,
        "xdg": lab.root.join(".config"),
        "global": lab.root.join("gitconfig"),
        "nosystem": "1",
    });
    fs::write(&ready, owner.to_string()).unwrap();
    let mut request = lab.command(crate::common::aigit_bin(), &lab.repo());
    request
        .env_remove("AIGIT_NO_LIB")
        .env_remove("AIGIT_NO_SERVICE");
    request
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", "");
    let result = request.arg("ls").output().unwrap();
    assert!(result.status.success(), "{result:?}");
    let job: Value = serde_json::from_slice(&fs::read(dir.join("job.json")).unwrap()).unwrap();
    assert_eq!(job["pid"], 0, "{job}");
    assert!(!lab.data().join("queue.log").exists());
    fs::remove_file(ready).unwrap();
    ask_main(&lab, &main, 1, &[]);
    lab.wait_followed(&idle, &main);
    assert_eq!(head(&lab, &idle), main);
    assert_eq!(lab.read(&idle, "next"), "next");
}

#[test]
fn a_blocked_main_checkout_leaves_the_other_directories_runnable() {
    let lab = Lab::new("blocked-main-handoff");
    let repo = lab.repo();
    lab.quiet(&repo, &["connect", repo.to_str().unwrap()]);
    let (writer, idle) = (lab.connect("writer"), lab.connect("idle"));
    let gate = lab.root.join("gate");
    slow_follow(&lab, &repo, &gate, "");
    let release = ReleaseGate(&gate);
    lab.write(&writer, "new", "new\n");
    lab.ok(&writer, &["land", "--no-wait"]);
    lab.wait_until("main checkout running its callback", || {
        gate.join("started").exists()
    });
    let main = lab.main();
    ask_main(&lab, &main, 1, &[]);
    before_follow_returns(&lab, &gate, "independent peer progresses", || {
        head(&lab, &idle) == main
    });
    assert_eq!(lab.read(&idle, "new"), "new\n");
    drop(release);
    lab.wait_followed(&repo, &main);
}

// The normal walk has four workers. Whichever four are assigned first,
// a later wake must be able to reach the fifth at the very same main.
#[test]
fn an_entire_walk_in_callbacks_can_yield_to_another_runner() {
    let lab = Lab::new("all-workers-busy");
    let writer = lab.connect("writer");
    let peers: Vec<_> = (0..5).map(|n| lab.connect(&format!("peer{n}"))).collect();
    let gates: Vec<_> = (0..5).map(|n| lab.root.join(format!("gate{n}"))).collect();
    for (peer, gate) in peers.iter().zip(&gates) {
        slow_follow(&lab, peer, gate, "");
    }
    let release: Vec<_> = gates.iter().map(|g| ReleaseGate(g)).collect();
    lab.write(&writer, "new", "new\n");
    lab.quiet(&writer, &["land", "--no-wait"]);
    let main = lab.main();
    let started = || gates.iter().filter(|g| g.join("started").exists()).count();
    ask_main(&lab, &main, 1, &[]);
    lab.wait_until("all workers paused", || started() == 4);
    ask_main(&lab, &main, 1, &[]);
    lab.wait_until("last peer reaches its callback", || {
        assert!(gates.iter().all(|g| !g.join("returned").exists()));
        started() == 5
    });
    drop(release);
    for peer in peers {
        lab.wait_followed(&peer, &main);
        assert_eq!(head(&lab, &peer), main);
        assert_eq!(lab.read(&peer, "new"), "new\n");
    }
}

// A detached runner exited after the callback wrote the file but before
// updating HEAD. The same request must be sufficient to resume that target.
#[test]
fn a_query_restarts_an_interrupted_background_follow() {
    let lab = Lab::new("interrupted-follow");
    let (writer, idle) = (lab.connect("writer"), lab.connect("idle"));
    let gate = lab.root.join("gate");
    slow_follow(&lab, &idle, &gate, "");
    fs::write(gate.join("go"), "").unwrap();
    let old = lab.main();
    lab.write(&writer, "new.txt", "new\n");
    lab.quiet(&writer, &["land", "--no-wait"]);
    let main = lab.main();
    assert_ne!(old, main);
    ask_main(&lab, &main, 1, &[("AIGIT_FAILPOINT", "follow_ran")]);
    lab.wait_until("callback wrote new.txt", || idle.join("new.txt").exists());
    lab.wait_idle();
    assert_eq!(lab.read(&idle, "new.txt"), "new\n");
    assert_eq!(head(&lab, &idle), old);

    ask_main(&lab, &main, 1, &[]);
    lab.wait_followed(&idle, &main);
    assert_eq!(head(&lab, &idle), main);
    assert_eq!(lab.read(&idle, "new.txt"), "new\n");
}

// A new directory at the same main, then a new main, are distinct wakes.
// Neither can wait for a slow callback in the first background runner.
#[test]
fn a_slow_background_follow_does_not_hide_new_work() {
    let lab = Lab::new("new-follow-work");
    let (writer, slow) = (lab.connect("writer"), lab.connect("slow"));
    let old = lab.main();
    let peer = plain_worktree(&lab, &old);
    let gate = lab.root.join("gate");
    slow_follow(&lab, &slow, &gate, "");
    let release = ReleaseGate(&gate);
    lab.write(&writer, "first.txt", "first\n");
    lab.ok(&writer, &["land", "--no-wait"]);
    let first = lab.main();
    assert_ne!(first, old);
    before_follow_returns(&lab, &gate, "slow callback and writer caught up", || {
        gate.join("started").exists() && head(&lab, &writer) == first
    });

    lab.ok(&lab.repo(), &["connect", peer.to_str().unwrap()]);
    before_follow_returns(&lab, &gate, "new peer follows the same target", || {
        head(&lab, &peer) == first
    });
    assert_eq!(lab.read(&peer, "first.txt"), "first\n");
    lab.write(&writer, "second.txt", "second\n");
    lab.ok(&writer, &["land", "--no-wait"]);
    let second = lab.main();
    assert_ne!(first, second);
    before_follow_returns(&lab, &gate, "peer follows the new target", || {
        head(&lab, &peer) == second
    });
    assert_eq!(lab.read(&peer, "second.txt"), "second\n");
    assert_eq!(head(&lab, &slow), old);
    drop(release);
    lab.wait_followed(&slow, &second);
    assert_eq!(head(&lab, &slow), second);
    assert_eq!(lab.read(&slow, "first.txt"), "first\n");
    assert_eq!(lab.read(&slow, "second.txt"), "second\n");
}
