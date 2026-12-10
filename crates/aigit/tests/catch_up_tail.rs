//! Unified catch-up tail (`reached_main`), `queue::IN_LINE` vs `queue::WORKED_ON`,
//! `follow_by` guards and single-run deduplication, `abandon` cancel-before-reset
//! order, `publish_only` empty-version guard, and reverted-change binding (W05).
mod common;

use common::{Lab, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

// W05 #1: reverted change stays open & attached (`origins.attached == 1` + local
// `aigit-work.json`), `sync`/`status` do NOT enter a forget/worked_here rebind loop,
// `status` prompts to continue editing or `aigit abandon`, and `abandon` closes cleanly.
#[test]
fn reverted_change_keeps_binding_without_forget_rebind_loop() {
    let lab = Lab::new("ct-w05-1-revert");
    lab.no_follow();
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "v1");
    let enq = lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = enq["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["queue", "run"]);
    // `w1` hasn't caught up yet (`origins.attached == 1`, change still open).
    let rev = lab.request(json!({"op": "revert", "change": c1}));
    assert_eq!(rev.code, 0, "{}", rev.out);
    lab.quiet(&repo, &["queue", "run"]);

    // `sync` absorbs revert commit: files match main, change stays open & bound locally.
    let synced = lab.quiet(&w1, &["sync"]);
    assert!(synced["closed"].is_null(), "{synced}");
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");

    // Repeated `status` never prints a `worked_here` recovery warning on stderr and
    // shows the clear guidance prompt.
    let st_run = lab.run(&w1, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(st_run.code, 0, "{} {}", st_run.out, st_run.err);
    assert!(
        st_run.err.trim().is_empty(),
        "must not rebind-loop: {}",
        st_run.err
    );
    assert_eq!(st_run.json["status"]["change"]["id"], c1.as_str());
    let text = lab.text(&w1, &["status"]);
    assert!(
        text.contains("已撤回，可以接着改或者 aigit abandon"),
        "{text}"
    );

    // `abandon` closes `c1` cleanly.
    lab.ok(&w1, &["abandon"]);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "abandoned", "{shown}");
}

// W05 #2: recovering an in-progress `merging` record in `spread` (`settle_in_progress`) calls
// `reached_main`, closes the landed change, and records `last_landed`.
#[test]
fn settle_pending_merging_recovery_calls_reached_main_and_closes_change() {
    let lab = Lab::new("ct-w05-2-settle-merging");
    lab.no_follow();
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two");
    let enq = lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = enq["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();

    // Crash `sync` in `w1` right after `merge_files` (leaving `merging` set with empty `unresolved`).
    let died = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");

    // Re-enable follow and run `queue run`: `spread` -> `settle_in_progress` finishes `merging`
    // AND runs `reached_main`, closing `c1` as `landed` and recording `last_landed`.
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(head(&lab, &w1), m1);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(st["last_landed"]["change"], c1.as_str(), "{st}");
}

// W05 #3: `after_main_checkout_ff` skips `snapshot()` (`git add -A`) when the enlisted
// main checkout has no open change, while still closing an open empty/landed change.
#[test]
fn after_main_checkout_ff_skips_snapshot_without_open_change() {
    let lab = Lab::new("ct-w05-3-skip-snap");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.quiet(&repo, &["sync"]); // enlist main checkout, with no open change

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let trace = lab.root.join("trace-ff");
    fs::create_dir_all(&trace).unwrap();
    let r = lab.run(
        &repo,
        &["queue", "run"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.branch_main(), lab.main());

    // Check trace2 logs: `repo` should NOT run `git add -A` (snapshot) since it has no open change.
    let repo_str = repo.to_string_lossy().into_owned();
    for entry in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(entry.unwrap().path()).unwrap().lines() {
            let ev: Value = serde_json::from_str(line).unwrap();
            if ev["event"] == "start" {
                let argv: Vec<&str> = ev["argv"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let is_repo_add = argv.contains(&repo_str.as_str())
                    && argv.contains(&"add")
                    && argv.contains(&"-A");
                assert!(
                    !is_repo_add,
                    "after_main_checkout_ff must skip snapshot when no open change: {argv:?}"
                );
            }
        }
    }
}

// W05 #4: `follow_by` checks `ignored_in_the_way` BEFORE running `followCommand`,
// distinguishes `Blocked` vs `Deferred` (busy lock does NOT write "不是主干的样子"),
// and `run_queue` invokes a failing `followCommand` on an enlisted main checkout ONCE.
#[test]
fn follow_by_guards_ignored_files_and_runs_once_per_queue_round() {
    // (a) Ignored file blocks BEFORE `followCommand` is even spawned.
    let lab = Lab::new("ct-w05-4-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    let ran_flag = lab.root.join("follow-ran");
    let script = format!("#!/bin/sh\ntouch '{}'\nexit 0\n", ran_flag.display());
    let fake = lab.root.join("follow-flag.sh");
    write_exec(&fake, &script);
    lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    lab.git(
        &w2,
        &[
            "config",
            "--worktree",
            "aigit.followCommand",
            fake.to_str().unwrap(),
        ],
    );

    lab.write(&w2, "local.txt", "precious\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    assert!(
        !ran_flag.exists(),
        "followCommand must not run when ignored file blocks"
    );
    assert_eq!(lab.read(&w2, "local.txt"), "precious\n");
    let err = lab.quiet(&w2, &["status"])["catch_up_error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        err.contains("local.txt"),
        "expected ignored file in catch_up_error: {err}"
    );

    // (b) Enlisted main checkout with failing `followCommand`: `queue run` invokes it ONCE (not twice).
    let lab2 = Lab::new("ct-w05-4-once");
    let repo2 = lab2.repo();
    let w3 = lab2.connect("w3");
    lab2.quiet(&repo2, &["sync"]); // enlist main checkout
    let count_file = lab2.root.join("count.txt");
    let fail_script = format!(
        "#!/bin/sh\necho x >> '{}'\necho boom >&2\nexit 1\n",
        count_file.display()
    );
    let fail_cmd = lab2.root.join("follow-fail.sh");
    write_exec(&fail_cmd, &fail_script);
    lab2.git(&repo2, &["config", "extensions.worktreeConfig", "true"]);
    lab2.git(
        &repo2,
        &[
            "config",
            "--worktree",
            "aigit.followCommand",
            fail_cmd.to_str().unwrap(),
        ],
    );

    lab2.set_line(&w3, "f.txt", 2, "two");
    lab2.quiet(&w3, &["land", "--no-wait"]);
    let qr = lab2.run(&repo2, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(qr.code, 0, "{} {}", qr.out, qr.err);
    let calls = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(
        calls, 1,
        "run_queue must invoke failing followCommand ONCE, not twice"
    );
}

// W05 #5: `abandon` asks `pre-land(stage:"cancel")` BEFORE modifying worktree files,
// index, or HEAD: when denied, worktree edits, staged index, HEAD, and open change stay intact.
#[test]
fn abandon_asks_pre_land_cancel_before_modifying_worktree_or_head() {
    let lab = Lab::new("ct-w05-5-abandon");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    let script = "input=$(cat)\n\
        case \"$input\" in *'\"stage\":\"cancel\"'*) echo '{\"decision\":\"deny\",\"reason\":\"locked\"}'; exit 0;; esac\n\
        echo '{\"decision\":\"pending\",\"reason\":\"remote\",\"ask_cancel\":true}'";
    lab.plugin("guard", script);
    lab.name_plugin("aigit.preLand", "guard");

    lab.set_line(&w1, "f.txt", 2, "keep-my-work");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = lab.change(&w1);
    lab.quiet(&repo, &["queue", "run"]);

    // Advance main from w2 (bypassing hook via direct ref) so HEAD != main too.
    let m0 = lab.main();
    lab.set_line(&w2, "f.txt", 8, "eight");
    let t = {
        lab.git(&w2, &["add", "-A"]);
        lab.git(&w2, &["write-tree"])
    };
    let m1 = lab.git(&repo, &["commit-tree", &t, "-p", &m0, "-m", "ext"]);
    lab.git(&repo, &["update-ref", common::MAIN, &m1, &m0]);

    let w1_head_before = head(&lab, &w1);
    let ab = lab.run(&w1, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(
        ab.code, 0,
        "abandon must fail when cancel hook denies: {}",
        ab.out
    );
    assert_eq!(
        lab.line(&w1, "f.txt", 2),
        "keep-my-work",
        "files must stay untouched"
    );
    assert_eq!(head(&lab, &w1), w1_head_before, "HEAD must stay untouched");
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}

// W05 #6: `publish_only` skips creating an empty version (`tree == base`) when a
// `waiting` queue entry prevents auto-close, matching `sync`.
#[test]
fn publish_only_skips_empty_version_while_waiting_in_queue() {
    let lab = Lab::new("ct-w05-6-empty-ver");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    let v1 = lab.ok(&w1, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let c1 = lab.change(&w1);
    lab.hook("echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'");
    lab.request(json!({"op": "enqueue", "change": c1, "version": v1}));
    lab.settle();

    // Undo local edit back to base tree and run `publish`: must NOT record a 2nd empty version.
    lab.set_line(&w1, "f.txt", 2, "2");
    let pub_r = lab.ok(&w1, &["publish"]);
    assert!(
        pub_r["published"].is_null(),
        "must not publish empty version: {pub_r}"
    );
    assert!(
        pub_r["closed"].is_null(),
        "waiting entry must prevent close: {pub_r}"
    );
    let shown = lab.ok(&lab.repo(), &["show", &c1]);
    assert_eq!(shown["versions"], 1, "must stay at 1 version: {shown}");
}

// Migrated from `mirror_main_checkout.rs`: main checkout reverted edit auto-closes after follow.
#[test]
fn main_checkout_reverted_edit_auto_closes_after_follow_fast_forwards() {
    let lab = Lab::new("ct-main-co-empty");
    let repo = lab.repo();
    let w2 = lab.connect("w2");

    lab.set_line(&repo, "f.txt", 2, "temp");
    lab.quiet(&repo, &["publish"]);
    let c1 = lab.change(&repo);
    lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);

    lab.write(&w2, "other.txt", "other\n");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    assert_eq!(lab.branch_main(), lab.main());
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "empty", "{shown}");
    assert_eq!(
        lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        0
    );
}

// Migrated from `mirror_main_checkout.rs`: external main advance triggers spread & closes landed change.
#[test]
fn external_main_advance_triggers_spread_and_auto_closes_landed_change() {
    let lab = Lab::new("ct-ext-main-spread");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "from-upstream");
    let pub_r = lab.quiet(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let version = pub_r["published"].as_str().unwrap().to_string();
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let msg = format!("upstream landing\n\nAigit-Change: {c1}\nAigit-Version: {version}\n");
    let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", &msg]);
    lab.git(&repo, &["update-ref", common::MAIN, &m1, &m0]);

    let r = lab.run(
        &repo,
        &["request"],
        &[],
        Some(r#"{"protocol":2,"op":"main"}"#),
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    lab.wait_until("idle workdirs catch up", || {
        head(&lab, &w1) == m1 && head(&lab, &w2) == m1
    });
    lab.settle();

    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.line(&w2, "f.txt", 2), "from-upstream");
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
}

// Migrated from `mirror_main_checkout.rs`: catch-up does not close when HEAD moved before finalize.
#[test]
fn catch_up_does_not_close_change_when_head_switches_before_finalize() {
    let lab = Lab::new("ct-head-switch");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.git(&w1, &["commit", "-q", "--allow-empty", "-m", "w1-local"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    let queued = lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = queued["entry"]["change"].as_str().unwrap().to_string();

    let gate = lab.root.join("catchup-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("catch_up_before_finalize={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("catch_up paused before finalize", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&w1, &["reset", "-q", "--soft", &m0]);
        fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });

    assert_eq!(head(&lab, &w1), m0);
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}
