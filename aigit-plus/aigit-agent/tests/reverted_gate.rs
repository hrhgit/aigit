//! Regression tests for Req 6 single auto-land gate on unchanged reverted content:
//! F01, F02, F03, F04, F05, F06, F07, F17-agent, F19, F20.
mod common;

use common::{Scene, Sub, undelivered, wait_dir_caught_up, wait_for};
use serde_json::{Value, json};
use std::fs;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

fn revert_and_deliver(scene: &Scene, target: &str, reason: &str) {
    let mut args = vec!["revert", target];
    if !reason.is_empty() {
        args.push("-m");
        args.push(reason);
    }
    let rev = scene.aigit(&scene.repo, &args);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.settle();
    run_plugins(scene);
}

fn land_f_and_revert(scene: &Scene, dir: &str, session: &str, val: &str, reason: &str) -> String {
    scene.session_start(dir, session);
    scene.edit(dir, session, "f.txt", val);
    assert!(scene.stop(dir, session, Some(0), false).is_null());
    wait_dir_caught_up(scene, dir);
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.prompt(dir, session);
    revert_and_deliver(scene, &l1, reason);
    wait_dir_caught_up(scene, dir);
    l1
}

// F01: editing an UNRELATED file (`g.txt`) after hearing about reverted `f.txt`
// must NOT open the auto-land gate or re-land unchanged `f.txt`.
#[test]
fn f01_editing_unrelated_file_does_not_autoland_unchanged_reverted_file() {
    let scene = Scene::new("f01-unrelated", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    land_f_and_revert(&scene, "a", "s1", "one\nreverted-l1\nthree\n", "回退 f");

    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(
        Scene::said(&stop1).contains("被撤回了：回退 f。"),
        "{stop1}"
    );

    // Next turn: edit ONLY unrelated `g.txt`, leave `f.txt` untouched!
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "g.txt", "unrelated-g\n");
    let stop2 = scene.stop("a", "s1", Some(0), false);
    assert!(stop2.is_null(), "already told once: {stop2}");
    scene.settle();

    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "F01: unchanged reverted f.txt must NOT auto-land after editing unrelated g.txt"
    );
}

// F02: local commit + `aigit sync` (which triggers `merge_finalize_subject` /
// signal 1 in `hook_land`) MUST NOT bypass the single auto-land gate for
// unchanged reverted `f.txt`.
#[test]
fn f02_merge_finalize_local_commit_does_not_bypass_auto_land_gate() {
    let scene = Scene::new("f02-merge-finalize", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nreverted-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Hold `a` so revert doesn't spread yet; create a local unlanded commit on `g.txt`.
    scene.prompt("a", "s1");
    scene.config("aigit.follow", "false");
    scene.write("a", "g.txt", "local-g-commit\n");
    scene.git(&scene.dir("a"), &["add", "g.txt"]);
    scene.git(&scene.dir("a"), &["commit", "-q", "-m", "local g commit"]);
    revert_and_deliver(&scene, &l1, "不要经 finalize 落回");

    // Run `aigit sync` through Bash hook -> crosses R1 with a catch-up merge over the
    // local commit (`merge_finalize_subject` picks up "local g commit"). Must NOT land!
    let _ = scene.aigit(&scene.dir("a"), &["sync"]);
    let bash_reply = scene.bash("a", "s1", "aigit sync");
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "F02: aigit sync over local commit must NOT auto-land unchanged reverted f.txt"
    );

    let stop = scene.stop("a", "s1", Some(0), false);
    let combined = format!("{}\n{}", Scene::said(&bash_reply), Scene::said(&stop));
    assert!(
        combined.contains("被撤回了：不要经 finalize 落回。"),
        "F02: agent must be told about reverted f.txt (either on bash or Stop):\nbash={bash_reply}\nstop={stop}"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "F02: f.txt must remain off main after Stop"
    );
}

// F03: ordinary `git commit` of an unrelated file must NOT bypass the auto-land
// gate for unchanged reverted `f.txt`; explicit `aigit land` DOES bypass the gate.
#[test]
fn f03_git_commit_does_not_bypass_gate_but_explicit_aigit_land_does() {
    // F03: `git commit` of unrelated file `g.txt` must NOT auto-land unchanged `f.txt`.
    let scene = Scene::new("f03-commit-gate", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    land_f_and_revert(
        &scene,
        "a",
        "s1",
        "one\nreverted-f\nthree\n",
        "不要原样落回",
    );

    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");

    scene.prompt("a", "s1");
    scene.write("a", "g.txt", "commit-only-g\n");
    scene.git(&scene.dir("a"), &["add", "g.txt"]);
    scene.git(&scene.dir("a"), &["commit", "-q", "-m", "commit g only"]);
    let bash_out = scene.bash("a", "s1", "git commit -m 'commit g only'");
    let _ = bash_out;
    scene.settle();

    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "F03: git commit of unrelated g.txt must NOT bypass auto-land gate"
    );

    // Explicit `aigit land` bypasses the agent auto-land gate.
    let explicit = scene.aigit(&scene.dir("a"), &["land"]);
    assert_eq!(explicit["ok"], true, "{explicit}");
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nreverted-f\nthree\n")
    );
}

// F04: a `Helper` subagent touching reverted `f.txt` must NOT steal `reverted:*`
// (owner must stay MAIN) and must NOT open the gate for unchanged `f.txt`.
#[test]
fn f04_helper_subagent_cannot_steal_reverted_todo_or_open_gate() {
    let scene = Scene::new("f04-helper", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let helper = Sub {
        id: "h1",
        parent: None,
    };

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nmain-v1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_end("a", "s1");

    // Revert while session ended -> note hung; new session starts and helper touches f.txt & g.txt.
    revert_and_deliver(&scene, &l1, "主会话改动被撤");
    wait_dir_caught_up(&scene, "a");

    scene.session_start("a", "s2");
    scene.prompt("a", "s2");
    // Helper reads/writes f.txt (leaving it unchanged or touching g.txt) -> helper must NOT steal `reverted:*`!
    let h_edit = scene.sub_edit("a", "s2", helper, "f.txt", "one\nmain-v1\nthree\n");
    assert!(
        !Scene::said(&h_edit).contains("被撤回了"),
        "F04: helper must not steal main's reverted todo on Edit: {h_edit}"
    );
    let _ = scene.sub_edit("a", "s2", helper, "g.txt", "helper-g\n");
    let h_stop = scene.sub_stop("a", "s2", helper, false);
    assert!(
        !Scene::said(&h_stop).contains("被撤回了"),
        "F04: helper must not steal main's reverted todo on SubagentStop: {h_stop}"
    );

    // Main's Stop receives the reverted todo AND does NOT auto-land unchanged f.txt!
    let main_stop = scene.stop("a", "s2", Some(0), false);
    assert_eq!(
        main_stop["decision"], "block",
        "F04: main must receive reverted todo: {main_stop}"
    );
    assert!(
        Scene::said(&main_stop).contains("被撤回了：主会话改动被撤。"),
        "{main_stop}"
    );
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
}

// F05: switching to a new session `s2` must NOT open the auto-land gate when `f.txt`
// is still unchanged, AND `s2` must hear the revert todo (never blocked silently).
#[test]
fn f05_session_switch_keeps_gate_closed_and_informs_new_session() {
    let scene = Scene::new("f05-session-switch", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    land_f_and_revert(&scene, "a", "s1", "one\ns1-reverted\nthree\n", "s1 撤回");

    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    scene.session_end("a", "s1");

    // New session `s2` edits only `g.txt` and stops -> MUST NOT auto-land unchanged `f.txt`,
    // and MUST inform `s2` why it didn't land!
    scene.session_start("a", "s2");
    scene.prompt("a", "s2");
    scene.edit("a", "s2", "g.txt", "s2-g\n");
    let stop2 = scene.stop("a", "s2", Some(0), false);
    assert_eq!(
        stop2["decision"], "block",
        "F05: new session must be told about unchanged reverted f.txt: {stop2}"
    );
    assert!(
        Scene::said(&stop2).contains("被撤回了：s1 撤回。"),
        "{stop2}"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "F05: unchanged reverted f.txt must not auto-land in new session"
    );
}

// F06: rolling back multiple landings (`L1` on `f.txt` + `L2` on `g.txt`) must deliver
// BOTH reverted landings (old `last_entry(state="landed")` must NOT wipe `L1`).
#[test]
fn f06_earlier_live_landing_does_not_wipe_other_reverted_landing() {
    let scene = Scene::new("f06-two-landings", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let init = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_start("a", "s1");

    // Land L1 on f.txt.
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");

    // Land L2 on g.txt.
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "g.txt", "from-l2\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");

    // Roll back to `init` (`--to`), reverting BOTH L1 and L2 in one rollback commit!
    scene.prompt("a", "s1");
    let rev = scene.aigit(&scene.repo, &["revert", "--to", &init, "-m", "一并撤回"]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.settle();
    run_plugins(&scene);
    wait_dir_caught_up(&scene, "a");

    // TurnEnd MUST block and mention BOTH `f.txt` (L1) and `g.txt` (L2), and NOT auto-land either!
    let stop = scene.stop("a", "s1", Some(0), false);
    assert_eq!(
        stop["decision"], "block",
        "F06: Stop must deliver reverts: {stop}"
    );
    let said = Scene::said(&stop);
    assert!(
        said.contains("`f.txt`") && said.contains("`g.txt`"),
        "F06: both L1 (f.txt) and L2 (g.txt) must be reported:\n{said}"
    );
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g\n"));
}

// F07: even if `on-event` never ran (`AIGIT_NO_RUNNER=1` during revert + queue run),
// computing directly from CLI `status` still blocks auto-land and delivers the revert todo!
#[test]
fn f07_spread_without_on_event_still_gates_and_speaks() {
    let scene = Scene::new("f07-no-on-event", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Revert and spread with `AIGIT_NO_RUNNER=1` — intentionally DO NOT run `plugin run`!
    scene.prompt("a", "s1");
    let rev = scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "未收事件也拦"]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.aigit_quiet(&scene.repo, &["queue", "run"]);

    // Stop MUST still gate unchanged f.txt AND deliver the revert todo!
    let stop = scene.stop("a", "s1", Some(0), false);
    assert_eq!(
        stop["decision"], "block",
        "F07: Stop must gate and speak even if on-event never ran: {stop}"
    );
    assert!(
        Scene::said(&stop).contains("被撤回了：未收事件也拦。"),
        "{stop}"
    );
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
}

// F19: after hearing revert on `Edit(f.txt)` (modifying `f.txt`), the VERY NEXT `Stop`
// must auto-land immediately without getting stuck!
#[test]
fn f19_modifying_reverted_file_on_first_touch_unblocks_immediate_stop() {
    let scene = Scene::new("f19-touch-unblock", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\ns1-work\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_end("a", "s1");

    revert_and_deliver(&scene, &l1, "请改一下再落");
    wait_dir_caught_up(&scene, "a");

    // New session `s2` edits `f.txt` directly -> hears revert right on `Edit`, then stops -> MUST LAND!
    scene.session_start("a", "s2");
    scene.prompt("a", "s2");
    let edit_f = scene.edit("a", "s2", "f.txt", "one\ns2-fixed\nthree\n");
    assert!(
        Scene::said(&edit_f).contains("被撤回了：请改一下再落。"),
        "{edit_f}"
    );
    let stop = scene.stop("a", "s2", Some(0), false);
    assert!(stop.is_null(), "{stop}");
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ns2-fixed\nthree\n"),
        "F19: modified f.txt must land on immediate Stop without stalling"
    );
}

// F17-agent + F20: an uncrossed directory (follow=false, still on M0 or L1 before R1)
// must NOT speak about an uncrossed revert and must NOT be blocked from landing unrelated work!
#[test]
fn f17_f20_uncrossed_dir_does_not_speak_and_is_not_blocked_from_landing() {
    let scene = Scene::new("f20-uncrossed", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Turn off follow so `a` stays at L1 (uncrossed) after L1 is reverted!
    scene.config("aigit.follow", "false");
    scene.prompt("a", "s1");
    revert_and_deliver(&scene, &l1, "未越过不要拦");

    assert!(
        undelivered(&scene, "a").is_empty(),
        "F17: uncrossed dir must not hang reverted todo"
    );

    // Edit unrelated `g.txt` while still uncrossed -> Stop MUST NOT block and MUST land `g.txt`!
    scene.edit("a", "s1", "g.txt", "g-while-uncrossed\n");
    let stop = scene.stop("a", "s1", Some(0), false);
    assert!(
        stop.is_null(),
        "F20: uncrossed dir must not be blocked from landing unrelated g.txt: {stop}"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("g-while-uncrossed\n"),
        "F20: unrelated g.txt must land while dir has not crossed R1"
    );
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "reverted f.txt must stay off main"
    );
    let _ = (fs::metadata(&scene.repo), Value::Null, json!({}));
}
