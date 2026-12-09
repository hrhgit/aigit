//! Kernel request `op: "advance"` with `rewind: true`: non-fast-forward main
//! move under `queue.lock` + `branch.lock`, sharing `reconcile`'s
//! `main_advanced` / `landings_dropped` path (with `why`).
mod common;

use common::*;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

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
fn advance_rewind_moves_to_older_commit_with_same_events_as_external_update_ref_plus_why() {
    let lab_ext = quiet_lab("adv-rewind-ext");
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

    let lab_req = quiet_lab("adv-rewind-req");
    let (start_req, m1_req, change1) = setup_with_carrier(&lab_req);
    let r = lab_req.request(json!({
        "op": "advance",
        "commit": start_req,
        "base": m1_req,
        "rewind": true,
        "why": "reset to baseline",
        "request_id": "adv-rewind-1",
    }));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["main"], start_req, "{}", r.out);
    assert_eq!(r.json["from"], m1_req, "{}", r.out);
    assert_eq!(r.json["advanced"], true, "{}", r.out);
    assert_eq!(r.json["merged"], false, "{}", r.out);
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
        "op": "advance",
        "commit": start_req,
        "base": m1_req,
        "rewind": true,
        "why": "reset to baseline",
        "request_id": "adv-rewind-1",
    }));
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["main"], start_req);
    assert_eq!(replay.json["from"], m1_req);
    assert_eq!(replay.json["advanced"], true);

    // No-op when `commit == base == main`.
    let noop = lab_req.request(json!({
        "op": "advance",
        "commit": start_req,
        "base": start_req,
        "rewind": true,
        "why": "already there",
    }));
    assert_eq!(noop.code, 0, "{}", noop.out);
    assert_eq!(noop.json["main"], start_req);
    assert_eq!(noop.json["from"], start_req);
    assert_eq!(noop.json["advanced"], false);
    assert_eq!(noop.json["merged"], false);
    assert_eq!(noop.json["dropped"], json!([]));
}

#[test]
fn advance_rewind_validation_stale_and_removed_set_main() {
    let lab = quiet_lab("adv-rewind-errors");
    let (start, m1, _) = setup_with_carrier(&lab);

    // Removed `set_main` op is rejected as unknown (`usage`).
    let gone = lab.request(json!({"op": "set_main", "to": start, "expect": m1}));
    assert_ne!(gone.code, 0, "{}", gone.out);
    assert_eq!(gone.json["error"], "usage", "{}", gone.out);

    // `rewind: true` requires `base`, cannot combine with `merge: true`, and rejects bad types.
    let no_base = lab.request(json!({"op": "advance", "commit": start, "rewind": true}));
    assert_eq!(no_base.json["error"], "usage", "{}", no_base.out);
    let with_merge = lab.request(json!({
        "op": "advance", "commit": start, "base": m1, "rewind": true, "merge": true,
    }));
    assert_eq!(with_merge.json["error"], "usage", "{}", with_merge.out);
    let bad_rewind = lab.request(json!({"op": "advance", "commit": start, "rewind": "yes"}));
    assert_eq!(bad_rewind.json["error"], "usage", "{}", bad_rewind.out);
    let bad_why = lab.request(json!({
        "op": "advance", "commit": start, "base": m1, "rewind": true, "why": 42,
    }));
    assert_eq!(bad_why.json["error"], "usage", "{}", bad_why.out);

    // Wrong `base` returns `stale` with current `main`.
    let stale = lab.request(json!({
        "op": "advance",
        "commit": start,
        "base": start,
        "rewind": true,
        "why": "stale base",
    }));
    assert_ne!(stale.code, 0, "{}", stale.out);
    assert_eq!(stale.json["error"], "stale", "{}", stale.out);
    assert_eq!(stale.json["data"]["main"], m1, "{}", stale.out);
    assert_eq!(lab.main(), m1);

    // Missing / non-commit targets return `not_found`.
    let missing = lab.request(json!({
        "op": "advance",
        "commit": "0123456789abcdef0123456789abcdef01234567",
        "base": m1,
        "rewind": true,
    }));
    assert_eq!(missing.json["error"], "not_found", "{}", missing.out);

    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{m1}^{{tree}}")]);
    let bad_tree = lab.request(json!({
        "op": "advance", "commit": tree, "base": m1, "rewind": true,
    }));
    assert_eq!(bad_tree.json["error"], "not_found", "{}", bad_tree.out);

    let blob = lab.git(&lab.repo(), &["rev-parse", &format!("{m1}:f.txt")]);
    let bad_blob = lab.request(json!({
        "op": "advance", "commit": blob, "base": m1, "rewind": true,
    }));
    assert_eq!(bad_blob.json["error"], "not_found", "{}", bad_blob.out);
    assert_eq!(lab.main(), m1);
}

/// Run a queued landing gated by `pre-land` hook while sending `advance(rewind: true)`
/// concurrently; asserts it waits on `queue.lock` until the hook is released.
fn run_gated_landing_with_rewind(
    lab: &Lab,
    hook_tail: &str,
    tag: &str,
    to: &str,
    base: &str,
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
        lab.wait_until_ok("pre-land hook reached", || {
            if reached.exists() {
                Ok(())
            } else {
                Err(format!(
                    "reached={} exists=false, runner_finished={}",
                    reached.display(),
                    runner.is_finished()
                ))
            }
        });

        let setter = s.spawn(|| {
            let r = lab.request(json!({
                "op": "advance",
                "commit": to,
                "base": base,
                "rewind": true,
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
            "advance(rewind:true) must wait on queue.lock while pre-land ({tag}) runs; got: {}",
            res.out
        );
        res
    })
}

#[test]
fn advance_rewind_waits_for_running_landing_and_does_not_interleave() {
    let lab = quiet_lab("adv-rewind-lock");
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

    // Subcase A: pre-land allows landing -> main advances to `m2`, rewind returns `stale`.
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 8, "second");
    let p2 = lab.ok(&w2, &["publish"]);
    lab.request(json!({
        "op": "enqueue",
        "change": lab.change(&w2),
        "version": p2["published"],
    }));
    let set_a = run_gated_landing_with_rewind(&lab, "exit 0", "allow", &start, &m1);
    let m2 = lab.main();
    assert_ne!(m2, m1);
    assert_ne!(set_a.code, 0, "{}", set_a.out);
    assert_eq!(set_a.json["error"], "stale", "{}", set_a.out);
    assert_eq!(set_a.json["data"]["main"], m2, "{}", set_a.out);
    assert_eq!(lab.main(), m2, "landing must not be clobbered");

    // Subcase B: pre-land denies landing -> main stays `m2`, rewind succeeds to `start`.
    lab.ok(&w1, &["sync"]);
    lab.set_line(&w1, "f.txt", 4, "third-denied");
    let p3 = lab.ok(&w1, &["publish"]);
    lab.request(json!({
        "op": "enqueue",
        "change": lab.change(&w1),
        "version": p3["published"],
    }));
    let deny = "printf '{\"decision\":\"reject\",\"message\":\"hold\"}\\n'\nexit 0";
    let set_b = run_gated_landing_with_rewind(&lab, deny, "deny", &start, &m2);
    assert_eq!(set_b.code, 0, "{} {}", set_b.out, set_b.err);
    assert_eq!(set_b.json["main"], start);
    assert_eq!(set_b.json["from"], m2);
    assert_eq!(lab.main(), start);
}

/// Set up `start -> L1 (c1 v1, line 2 = "v1")` and an enqueued follow-up `v2`
/// of the same change `c1` (still based on `start`, line 2 = "v2"), which merges
/// cleanly against BOTH `L1` (via `effective_base = v1`) and `start`.
fn setup_followup_version_on_landed_change(lab: &Lab) -> (String, String, i64) {
    let start = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    let p1 = lab.ok(&w1, &["publish"]);
    let change = lab.change(&w1);
    let v1 = p1["published"].as_str().unwrap().to_string();
    lab.request(json!({"op": "enqueue", "change": change, "version": v1}));

    // Publish v2 on the same change (still based on `start`) before v1 lands.
    lab.set_line(&w1, "f.txt", 2, "v2");
    let p2 = lab.ok(&w1, &["publish"]);
    let v2 = p2["published"].as_str().unwrap().to_string();
    assert_eq!(lab.change(&w1), change);

    lab.ok(&lab.repo(), &["queue", "run"]);
    let l1 = lab.main();
    assert_ne!(l1, start);

    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": v2}));
    assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
    let id = enq.json["entry"].as_i64().unwrap();
    (start, l1, id)
}

fn run_paused_queue_step(
    lab: &Lab,
    pause_dir: &Path,
    while_paused: impl FnOnce() -> Option<Run>,
) -> Option<Run> {
    fs::create_dir_all(pause_dir).unwrap();
    let repo = lab.repo();
    let mut runner_env = quiet_lab_env_from(lab);
    runner_env.push((
        "AIGIT_TEST_PAUSE".into(),
        format!("before_merge_onto={}", pause_dir.display()),
    ));
    thread::scope(|s| {
        let runner = s.spawn(|| run_with_env(&repo, &["queue", "run"], &runner_env));
        lab.wait_until_ok("before_merge_onto reached", || {
            pause_dir
                .join("reached")
                .exists()
                .then_some(())
                .ok_or_else(|| {
                    format!(
                        "waiting for reached; runner_finished={}",
                        runner.is_finished()
                    )
                })
        });
        let result = while_paused();
        let out = runner.join().unwrap();
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        result
    })
}

/// Concrete race proving why `advance(rewind: true)` MUST hold `queue.lock`:
/// if main is rewound (wiping `landings`) between `candidate::step` reading
/// `main_tree = tree(L1)` and `merges::effective_base` querying `landings`,
/// `merge3(start, v2, L1)` produces a phantom conflict and permanently rejects
/// `v2` even though `v2` merges cleanly against BOTH `L1` and `start`.
#[test]
fn rewind_holds_queue_lock_preventing_torn_read_phantom_conflict() {
    // Part A: without `queue.lock` (simulated via raw `update-ref` + `op:main` while
    // `queue run` pauses at `before_merge_onto`), `v2` is falsely rejected as `conflict`.
    let lab_unlocked = quiet_lab("adv-rewind-torn-unlocked");
    let (start_u, l1_u, id_u) = setup_followup_version_on_landed_change(&lab_unlocked);
    let pause_u = lab_unlocked.root.join("pause-unlocked");
    let repo_u = lab_unlocked.repo();
    run_paused_queue_step(&lab_unlocked, &pause_u, || {
        // Rewind main WITHOUT taking `queue.lock`, wiping `landings` while runner holds `L1`'s tree.
        lab_unlocked.git(&repo_u, &["update-ref", MAIN, &start_u]);
        assert_eq!(lab_unlocked.request(json!({"op": "main"})).code, 0);
        fs::write(pause_u.join("go"), "go\n").unwrap();
        None
    });
    let entry_u = lab_unlocked.entry(id_u);
    assert_eq!(entry_u["state"], "rejected", "{entry_u}");
    assert_eq!(
        entry_u["reason"], "conflict",
        "without queue.lock, torn read of L1_tree + empty landings causes phantom conflict: {entry_u}"
    );
    assert_ne!(l1_u, start_u);

    // Part B: `advance(rewind: true)` holds `queue.lock`, so it blocks while `queue run`
    // is paused at `before_merge_onto`; `v2` lands cleanly as `L2`, then rewind returns `stale`.
    let lab_locked = quiet_lab("adv-rewind-torn-locked");
    let (start_l, l1_l, id_l) = setup_followup_version_on_landed_change(&lab_locked);
    let pause_l = lab_locked.root.join("pause-locked");
    let done = AtomicBool::new(false);
    let rewind_res = thread::scope(|s| {
        run_paused_queue_step(&lab_locked, &pause_l, || {
            let setter = s.spawn(|| {
                let r = lab_locked.request(json!({
                    "op": "advance",
                    "commit": start_l,
                    "base": l1_l,
                    "rewind": true,
                    "why": "concurrent rewind during merge_onto",
                }));
                done.store(true, Ordering::SeqCst);
                r
            });
            thread::sleep(Duration::from_millis(300));
            let finished_early = done.load(Ordering::SeqCst);
            fs::write(pause_l.join("go"), "go\n").unwrap();
            let res = setter.join().unwrap();
            assert!(
                !finished_early,
                "advance(rewind:true) must block on queue.lock during merge_onto; got: {}",
                res.out
            );
            Some(res)
        })
    })
    .unwrap();
    let l2 = lab_locked.main();
    assert_ne!(l2, l1_l);
    assert_eq!(lab_locked.entry(id_l)["state"], "landed");
    assert_eq!(lab_locked.main_line("f.txt", 2), "v2");
    assert_eq!(rewind_res.json["error"], "stale", "{}", rewind_res.out);
    assert_eq!(rewind_res.json["data"]["main"], l2, "{}", rewind_res.out);
}

fn quiet_lab_env_from(lab: &Lab) -> Vec<(String, String)> {
    let mut env = lab.env.clone();
    env.push(("HOME".into(), lab.root.to_string_lossy().into_owned()));
    env.push((
        "GIT_CONFIG_GLOBAL".into(),
        lab.root.join("gitconfig").to_string_lossy().into_owned(),
    ));
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    env
}

fn run_with_env(dir: &Path, args: &[&str], envs: &[(String, String)]) -> Run {
    let mut cmd = Command::new(AIGIT);
    cmd.current_dir(dir).args(args).arg("--json");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Run {
        code: out.status.code().unwrap_or(-1),
        out: stdout,
        err: stderr,
        json,
    }
}

#[test]
fn advance_rewind_after_branch_reset_does_not_get_raced_by_mirror_align() {
    let lab = quiet_lab("adv-rewind-mirror");
    let repo = lab.repo();
    let (start, m1, _) = setup_with_carrier(&lab);
    lab.ok(&repo, &["status"]);
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/main"]), m1);

    // Mimic `aigit upstream reset`: move `refs/heads/main` first, then send `advance(rewind: true)`.
    lab.git(&repo, &["reset", "--keep", &start]);
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/main"]), start);

    let r = lab.request(json!({
        "op": "advance",
        "commit": start,
        "base": m1,
        "rewind": true,
        "why": "aigit upstream reset",
    }));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["main"], start);
    assert_eq!(r.json["from"], m1);
    assert_eq!(lab.main(), start);

    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(st["mirror"]["at"], start, "{st}");

    // Also verify `aigit request --stream` skips pre-align on `advance(rewind: true)`.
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
        "op": "advance",
        "commit": m1,
        "base": start,
        "rewind": true,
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
