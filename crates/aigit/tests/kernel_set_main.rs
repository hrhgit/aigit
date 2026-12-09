//! Kernel request `op: "set_main"`: non-fast-forward main move under lock,
//! sharing `reconcile`'s `main_advanced` / `landings_dropped` path (with `why`).
mod common;

use common::*;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

fn find_event(events: &[Value], kind: &str) -> Value {
    events
        .iter()
        .rfind(|e| e["kind"] == kind)
        .unwrap_or_else(|| panic!("missing event {kind} in {events:?}"))
        .clone()
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Set up a center at `start` -> landing `m1` (from w1) with w2 carrying `m1`.
fn setup_with_carrier(lab: &Lab) -> (String, String, String) {
    let start = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "from-w1");
    let pub1 = lab.ok(&w1, &["publish"]);
    let change1 = lab.change(&w1);
    let ver1 = pub1["published"].as_str().unwrap().to_string();
    lab.request(json!({"op": "enqueue", "change": change1, "version": ver1}));
    lab.ok(&lab.repo(), &["queue", "run"]);
    let m1 = lab.main();
    assert_ne!(m1, start);

    // w2 syncs to carry m1, then opens a change based on m1.
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 8, "from-w2");
    lab.ok(&w2, &["publish"]);
    (start, m1, change1)
}

#[test]
fn set_main_moves_to_older_commit_with_same_events_as_external_update_ref_plus_why() {
    let lab_ext = quiet_lab("set-main-ext");
    let (start_ext, _, _) = setup_with_carrier(&lab_ext);
    lab_ext.git(
        &lab_ext.repo(),
        &["update-ref", "refs/aigit/main", &start_ext],
    );
    let main_ext = lab_ext.request(json!({"op": "main"}));
    assert_eq!(main_ext.code, 0, "{}", main_ext.out);
    let ev_ext = lab_ext.events();
    let adv_ext = find_event(&ev_ext, "main_advanced");
    let drop_ext = find_event(&ev_ext, "landings_dropped");

    let lab_req = quiet_lab("set-main-req");
    let (start_req, m1_req, change1) = setup_with_carrier(&lab_req);
    let r = lab_req.request(json!({
        "op": "set_main",
        "to": start_req,
        "expect": m1_req,
        "why": "reset to baseline",
        "request_id": "set-main-1",
    }));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["main"], start_req, "{}", r.out);
    assert_eq!(r.json["from"], m1_req, "{}", r.out);
    let dropped = r.json["dropped"].as_array().expect("dropped array");
    assert_eq!(dropped.len(), 1, "{}", r.out);
    assert_eq!(dropped[0]["landing"], m1_req, "{}", r.out);
    assert_eq!(dropped[0]["change"], change1, "{}", r.out);
    assert_eq!(dropped[0]["paths"], json!(["f.txt"]), "{}", r.out);
    assert_eq!(lab_req.main(), start_req);

    // Compare `main_advanced` and `landings_dropped` shapes against external `update-ref`.
    let ev_req = lab_req.events();
    let adv_req = find_event(&ev_req, "main_advanced");
    let drop_req = find_event(&ev_req, "landings_dropped");

    assert_eq!(adv_req["data"]["from"], m1_req);
    assert_eq!(adv_req["data"]["to"], start_req);
    assert_eq!(adv_req["data"]["rewritten"], adv_ext["data"]["rewritten"]);
    assert_eq!(adv_req["data"]["external"], adv_ext["data"]["external"]);
    assert_eq!(adv_req["data"]["why"], "reset to baseline");
    assert!(adv_ext["data"].get("why").is_none());

    assert_eq!(drop_req["data"]["from"], m1_req);
    assert_eq!(drop_req["data"]["main"], start_req);
    assert_eq!(drop_req["data"]["why"], "reset to baseline");
    assert!(drop_ext["data"].get("why").is_none());
    assert_eq!(
        drop_req["data"]["landings"].as_array().unwrap().len(),
        drop_ext["data"]["landings"].as_array().unwrap().len()
    );
    assert_eq!(
        drop_req["data"]["landings"][0]["paths"],
        drop_ext["data"]["landings"][0]["paths"]
    );
    assert_eq!(
        drop_req["data"]["carriers"].as_array().unwrap().len(),
        drop_ext["data"]["carriers"].as_array().unwrap().len()
    );
    assert_eq!(
        drop_req["data"]["carriers"][0]["paths"],
        drop_ext["data"]["carriers"][0]["paths"]
    );

    // Same `request_id` replays the saved answer instead of returning `stale`.
    let replay = lab_req.request(json!({
        "op": "set_main",
        "to": start_req,
        "expect": m1_req,
        "why": "reset to baseline",
        "request_id": "set-main-1",
    }));
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["main"], start_req);
    assert_eq!(replay.json["from"], m1_req);

    // No-op when `to == expect == main`.
    let noop = lab_req.request(json!({
        "op": "set_main",
        "to": start_req,
        "expect": start_req,
        "why": "already there",
    }));
    assert_eq!(noop.code, 0, "{}", noop.out);
    assert_eq!(noop.json["main"], start_req);
    assert_eq!(noop.json["from"], start_req);
    assert_eq!(noop.json["dropped"], json!([]));
}

#[test]
fn set_main_returns_stale_on_wrong_expect_and_invalid_on_bad_target() {
    let lab = quiet_lab("set-main-errors");
    let (start, m1, _) = setup_with_carrier(&lab);

    let stale = lab.request(json!({
        "op": "set_main",
        "to": start,
        "expect": start,
        "why": "stale expect",
    }));
    assert_ne!(stale.code, 0, "{}", stale.out);
    assert_eq!(stale.json["error"], "stale", "{}", stale.out);
    assert_eq!(stale.json["data"]["main"], m1, "{}", stale.out);
    assert_eq!(lab.main(), m1);

    let missing = lab.request(json!({
        "op": "set_main",
        "to": "0123456789abcdef0123456789abcdef01234567",
        "expect": m1,
        "why": "missing",
    }));
    assert_ne!(missing.code, 0, "{}", missing.out);
    assert_eq!(missing.json["error"], "invalid", "{}", missing.out);
    assert_eq!(lab.main(), m1);

    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{m1}^{{tree}}")]);
    let bad_tree = lab.request(json!({
        "op": "set_main",
        "to": tree,
        "expect": m1,
        "why": "tree not commit",
    }));
    assert_ne!(bad_tree.code, 0, "{}", bad_tree.out);
    assert_eq!(bad_tree.json["error"], "invalid", "{}", bad_tree.out);
    assert_eq!(lab.main(), m1);

    let blob = lab.git(&lab.repo(), &["rev-parse", &format!("{m1}:f.txt")]);
    let bad_blob = lab.request(json!({
        "op": "set_main",
        "to": blob,
        "expect": m1,
        "why": "blob not commit",
    }));
    assert_ne!(bad_blob.code, 0, "{}", bad_blob.out);
    assert_eq!(bad_blob.json["error"], "invalid", "{}", bad_blob.out);
    assert_eq!(lab.main(), m1);
}

/// Run a queued landing gated by `pre-land` hook while sending `set_main` concurrently;
/// asserts `set_main` waits for the lock until the hook is released.
fn run_gated_landing_with_set_main(
    lab: &Lab,
    hook_tail: &str,
    tag: &str,
    to: &str,
    expect: &str,
) -> Run {
    let repo = lab.repo();
    let reached = lab.root.join(format!("hook-reached-{tag}"));
    let go = lab.root.join(format!("hook-go-{tag}"));
    lab.hook(&format!(
        "cat > /dev/null\n\
         touch '{}'\n\
         while [ ! -f '{}' ]; do sleep 0.02; done\n\
         {hook_tail}\n",
        reached.display(),
        go.display(),
    ));

    struct ReleaseOnDrop<'a>(&'a Path);
    impl Drop for ReleaseOnDrop<'_> {
        fn drop(&mut self) {
            let _ = fs::write(self.0, "go\n");
        }
    }

    let done = AtomicBool::new(false);
    thread::scope(|s| {
        let _release = ReleaseOnDrop(&go);
        let runner = s.spawn(|| {
            lab.ok(&repo, &["queue", "run"]);
        });
        wait_for_file(&reached, Duration::from_secs(10));

        let setter = s.spawn(|| {
            let r = lab.request(json!({
                "op": "set_main",
                "to": to,
                "expect": expect,
                "why": format!("concurrent {tag}"),
            }));
            done.store(true, Ordering::SeqCst);
            r
        });

        thread::sleep(Duration::from_millis(300));
        let finished_early = done.load(Ordering::SeqCst);
        fs::write(&go, "go\n").unwrap();
        runner.join().unwrap();
        let res = setter.join().unwrap();
        assert!(
            !finished_early,
            "set_main must wait on queue.lock while pre-land hook ({tag}) is running; got: {}",
            res.out
        );
        res
    })
}

#[test]
fn set_main_waits_for_running_landing_and_does_not_interleave() {
    let lab = quiet_lab("set-main-lock");
    let repo = lab.repo();
    let start = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // Initial landing `m1` so `start` is an older commit we can reset to.
    lab.set_line(&w1, "f.txt", 2, "first");
    let p1 = lab.ok(&w1, &["publish"]);
    lab.request(json!({
        "op": "enqueue",
        "change": lab.change(&w1),
        "version": p1["published"],
    }));
    lab.ok(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_ne!(m1, start);

    // Subcase A: pre-land allows landing -> main advances to `m2`, `set_main` returns `stale`.
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 8, "second");
    let p2 = lab.ok(&w2, &["publish"]);
    lab.request(json!({
        "op": "enqueue",
        "change": lab.change(&w2),
        "version": p2["published"],
    }));
    let set_a = run_gated_landing_with_set_main(&lab, "exit 0", "allow", &start, &m1);
    let m2 = lab.main();
    assert_ne!(m2, m1);
    assert_ne!(set_a.code, 0, "{}", set_a.out);
    assert_eq!(set_a.json["error"], "stale", "{}", set_a.out);
    assert_eq!(set_a.json["data"]["main"], m2, "{}", set_a.out);
    assert_eq!(lab.main(), m2, "landing must not be clobbered");

    // Subcase B: pre-land denies landing -> main stays `m2`, `set_main` succeeds to `start`.
    lab.ok(&w1, &["sync"]);
    lab.set_line(&w1, "f.txt", 4, "third-denied");
    let p3 = lab.ok(&w1, &["publish"]);
    lab.request(json!({
        "op": "enqueue",
        "change": lab.change(&w1),
        "version": p3["published"],
    }));
    let deny = "printf '{\"decision\":\"reject\",\"message\":\"hold\"}\\n'\nexit 0";
    let set_b = run_gated_landing_with_set_main(&lab, deny, "deny", &start, &m2);
    assert_eq!(set_b.code, 0, "{} {}", set_b.out, set_b.err);
    assert_eq!(set_b.json["main"], start);
    assert_eq!(set_b.json["from"], m2);
    assert_eq!(lab.main(), start);
}

#[test]
fn set_main_after_branch_reset_does_not_get_raced_by_mirror_align() {
    let lab = quiet_lab("set-main-mirror");
    let repo = lab.repo();
    let (start, m1, _) = setup_with_carrier(&lab);
    lab.ok(&repo, &["status"]);
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/main"]), m1);

    // Mimic `aigit upstream reset`: move `refs/heads/main` first, then send `set_main`.
    lab.git(&repo, &["reset", "--keep", &start]);
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/main"]), start);

    let r = lab.request(json!({
        "op": "set_main",
        "to": start,
        "expect": m1,
        "why": "aigit upstream reset",
    }));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["main"], start);
    assert_eq!(r.json["from"], m1);
    assert_eq!(lab.main(), start);

    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(st["mirror"]["at"], start, "{st}");

    // Also verify `aigit request --stream` skips pre-align on `set_main`.
    lab.git(&repo, &["reset", "--keep", &m1]);
    let mut child = Command::new(AIGIT)
        .current_dir(&repo)
        .args(["request", "--stream"])
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let line = json!({
        "op": "set_main",
        "to": m1,
        "expect": start,
        "why": "stream reset",
    });
    writeln!(child.stdin.as_mut().unwrap(), "{line}").unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ans: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["main"], m1, "{ans}");
    assert_eq!(lab.main(), m1);
}
