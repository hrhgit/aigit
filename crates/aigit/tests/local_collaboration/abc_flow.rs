//! End-to-end replay of `docs/plan-local/README.md` steps 1–3 across three
//! connected workdirs (A, B, C), `pre-land`, and independent `on-event`
//! subscribers.
use crate::common::{Lab, landed};
use crate::{
    assert_trunk_and_main_branch_level, has_event, head, hold, kept_events, lab_with_ten_line_g,
    land_and_drain_queue, line_of, register_barrier_subscriber, register_keeper,
    register_pre_land_logger, show_line, stage_half, staged, staged_line, wait_events_settled,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

struct Subscribers {
    entered: std::path::PathBuf,
    go: std::path::PathBuf,
    done: std::path::PathBuf,
    pre_land_log: std::path::PathBuf,
}

fn setup_plugins(lab: &Lab) -> Subscribers {
    let entered = lab.root.join("slow-entered");
    let go = lab.root.join("slow-go");
    let done = lab.root.join("slow-done");
    let pre_land_log = lab.root.join("pre-land-asked.jsonl");
    register_pre_land_logger(lab, "gate", &pre_land_log);
    register_barrier_subscriber(lab, "slow", &entered, &go, &done);
    register_keeper(lab, "fast");
    Subscribers {
        entered,
        go,
        done,
        pre_land_log,
    }
}

fn pre_land_asked(log_file: &Path) -> Vec<Value> {
    fs::read_to_string(log_file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn assert_a_held_and_half_staged(lab: &Lab, a: &Path, m0: &str, wt_line9: Option<&str>) {
    assert_eq!(head(lab, a), m0);
    assert_eq!(lab.branch(a), "refs/heads/aigit/a");
    assert_eq!(lab.line(a, "f.txt", 2), "2");
    assert_eq!(
        staged_line(lab, a, "g.txt", 2).as_deref(),
        Some("a-staged-l2")
    );
    assert_eq!(staged_line(lab, a, "g.txt", 8).as_deref(), Some("8"));
    assert_eq!(staged_line(lab, a, "g.txt", 9).as_deref(), Some("9"));
    assert_eq!(lab.line(a, "g.txt", 2), "a-staged-l2");
    assert_eq!(lab.line(a, "g.txt", 8), "a-unstaged-l8");
    assert_eq!(lab.line(a, "g.txt", 9), wt_line9.unwrap_or("9"));
    assert_eq!(lab.status(a), "MM g.txt");
}

fn publish_peer_conflict_and_land_b(
    lab: &Lab,
    a: &Path,
    b: &Path,
    c: &Path,
    m0: &str,
    subs: &Subscribers,
) -> String {
    // B and C edit the same line of f.txt: peer conflict becomes visible to both.
    lab.set_line(b, "f.txt", 2, "fix-b");
    let pub_b = lab.ok(b, &["publish"]);
    let vb = pub_b["published"].as_str().unwrap().to_string();
    lab.set_line(c, "f.txt", 2, "feat-c");
    let pub_c = lab.ok(c, &["publish"]);
    let vc = pub_c["published"].as_str().unwrap().to_string();

    let st_b_peer = lab.quiet(b, &["status", "--no-plugins"]);
    assert_eq!(
        st_b_peer["status"]["conflicts"][0]["paths"],
        json!(["f.txt"]),
        "B must see peer conflict with C: {st_b_peer}"
    );
    let st_c_peer = lab.quiet(c, &["status", "--no-plugins"]);
    assert_eq!(
        st_c_peer["status"]["conflicts"][0]["paths"],
        json!(["f.txt"]),
        "C must see peer conflict with B: {st_c_peer}"
    );
    lab.wait_until("fast receives B/C versions and conflict", || {
        let evs = kept_events(lab, "fast");
        has_event(&evs, |e| {
            e["kind"] == "version" && e["data"]["version"] == vb
        }) && has_event(&evs, |e| {
            e["kind"] == "version" && e["data"]["version"] == vc
        }) && has_event(&evs, |e| e["kind"] == "conflict_found")
    });
    assert!(!subs.done.exists(), "slow subscriber must stay paused");

    // B's small fix passes pre-land and lands early while A stays held.
    land_and_drain_queue(lab, b);
    let m1 = lab.main();
    assert_ne!(m1, m0);
    assert_trunk_and_main_branch_level(lab, &m1);
    assert_a_held_and_half_staged(lab, a, m0, None);
    m1
}

fn resolve_and_land_c(lab: &Lab, c: &Path, m0: &str, m1: &str, subs: &Subscribers) -> String {
    // C sees main conflict with B's landing without losing C's worktree edit.
    let st_c_main = lab.quiet(c, &["status", "--no-plugins"]);
    assert_eq!(st_c_main["behind"], true, "{st_c_main}");
    assert_eq!(
        st_c_main["catch_up_blocked"],
        json!(["f.txt"]),
        "{st_c_main}"
    );
    assert_eq!(st_c_main["catch_up_blocked_conflict"], true, "{st_c_main}");
    assert_eq!(
        st_c_main["status"]["conflicts"][0]["paths"],
        json!(["f.txt"]),
        "{st_c_main}"
    );
    assert_eq!(lab.line(c, "f.txt", 2), "feat-c");
    assert_eq!(head(lab, c), m0);

    // C resolves via `aigit merge` -> edit -> `aigit sync` -> `aigit land`.
    let merged = lab.ok(c, &["merge"]);
    assert_eq!(merged["unresolved"], json!(["f.txt"]), "{merged}");
    assert!(
        lab.read(c, "f.txt").contains("<<<<<<<"),
        "merge must write conflict markers"
    );
    lab.write(c, "f.txt", crate::common::LINES);
    lab.set_line(c, "f.txt", 2, "fix-b+feat-c");
    let synced_c = lab.ok(c, &["sync"]);
    assert_eq!(synced_c["behind"], false, "{synced_c}");
    assert_eq!(synced_c["unresolved"], json!([]), "{synced_c}");
    assert_eq!(synced_c["status"]["conflicts"], json!([]), "{synced_c}");
    assert_eq!(head(lab, c), m1);

    land_and_drain_queue(lab, c);
    let m2 = lab.main();
    assert_ne!(m2, m1);
    assert_trunk_and_main_branch_level(lab, &m2);

    // Fast subscriber received conflict clearance and both landings while slow stayed paused.
    lab.wait_until(
        "fast receives conflict_cleared and both B/C landings",
        || {
            let evs = kept_events(lab, "fast");
            has_event(&evs, |e| e["kind"] == "conflict_cleared")
                && has_event(&evs, |e| e["kind"] == "landed" && e["data"]["main"] == m1)
                && has_event(&evs, |e| e["kind"] == "landed" && e["data"]["main"] == m2)
        },
    );
    assert!(!subs.done.exists(), "slow subscriber must still be paused");
    assert_eq!(
        pre_land_asked(&subs.pre_land_log).len(),
        2,
        "pre-land must have checked both B and C"
    );
    m2
}

fn release_a_holds_catch_up_and_land(lab: &Lab, a: &Path, m0: &str, m2: &str, subs: &Subscribers) {
    // Release first hold (`test-bg`): still held by `turn`, stays at M0.
    let rel1 = lab.quiet(a, &["publish", "--release-hold", "test-bg", "--catch-up"]);
    assert_eq!(rel1["behind"], true, "{rel1}");
    assert_a_held_and_half_staged(lab, a, m0, None);

    // A adds another unstaged edit on line 9, then releases LAST hold (`turn`) with
    // NO further landing anywhere: A publishes v2 (base=M0) AND catches up to M2.
    lab.set_line(a, "g.txt", 9, "a-unstaged-l9");
    let rel2 = lab.quiet(a, &["publish", "--release-hold", "turn", "--catch-up"]);
    let va2 = rel2["published"]
        .as_str()
        .expect("A v2 published")
        .to_string();
    let ch_a = rel2["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(head(lab, a), m2, "{rel2}");
    assert_eq!(rel2["base"], m2, "{rel2}");
    assert_eq!(rel2["behind"], false, "{rel2}");
    assert_eq!(rel2["caught_up_from"], m0, "{rel2}");
    assert_eq!(rel2["caught_up_to"], m2, "{rel2}");
    assert_eq!(lab.main(), m2, "catch-up must not require a third landing");

    // Verify real Git worktree, index, and visible version after catch-up.
    assert_eq!(lab.line(a, "f.txt", 2), "fix-b+feat-c");
    assert_eq!(
        staged_line(lab, a, "f.txt", 2).as_deref(),
        Some("fix-b+feat-c")
    );
    let idx_g = staged(lab, a, "g.txt");
    assert_eq!(line_of(&idx_g, 2), Some("a-staged-l2"));
    assert_eq!(line_of(&idx_g, 8), Some("8"));
    assert_eq!(line_of(&idx_g, 9), Some("9"));
    assert_eq!(lab.line(a, "g.txt", 2), "a-staged-l2");
    assert_eq!(lab.line(a, "g.txt", 8), "a-unstaged-l8");
    assert_eq!(lab.line(a, "g.txt", 9), "a-unstaged-l9");
    assert_eq!(lab.status(a), "MM g.txt");
    assert_eq!(rel2["status"]["version"]["commit"], va2, "{rel2}");
    assert_eq!(rel2["status"]["version"]["base"], m0, "{rel2}");
    let shown_a = lab.quiet(&lab.repo(), &["show", &ch_a]);
    assert_eq!(shown_a["version"]["commit"], va2, "{shown_a}");
    assert_eq!(
        show_line(lab, a, &va2, "g.txt", 9).as_deref(),
        Some("a-unstaged-l9")
    );

    // Final landing keeps B+C's f.txt and brings A's g.txt onto trunk.
    let landed_a = lab.ok(a, &["land"]);
    assert!(landed(&landed_a), "{landed_a}");
    lab.settle();
    let m3 = lab.main();
    assert_trunk_and_main_branch_level(lab, &m3);
    assert_eq!(lab.main_line("f.txt", 2), "fix-b+feat-c");
    assert_eq!(lab.main_line("g.txt", 2), "a-staged-l2");
    assert_eq!(lab.main_line("g.txt", 8), "a-unstaged-l8");
    assert_eq!(lab.main_line("g.txt", 9), "a-unstaged-l9");
    assert_eq!(head(lab, a), m3);
    assert_eq!(lab.status(a), "");
    assert_eq!(pre_land_asked(&subs.pre_land_log).len(), 3);
}

#[test]
fn abc_held_half_staged_b_lands_c_resolves_events_and_a_catches_up_without_new_landing() {
    let lab = lab_with_ten_line_g("abc-e2e");
    let subs = setup_plugins(&lab);
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    let m0 = lab.main();

    // 1. A stages half of g.txt (line 2 staged, line 8 unstaged), takes two holds,
    //    and publishes so slow pauses on batch 1 while fast stays live.
    stage_half(
        &lab,
        &a,
        "g.txt",
        2,
        "a-staged-l2",
        Some((8, "a-unstaged-l8")),
    );
    hold(&lab, &a, &["test-bg", "turn"]);
    let pub_a1 = lab.ok(&a, &["publish"]);
    let va1 = pub_a1["published"].as_str().unwrap().to_string();
    assert_eq!(
        show_line(&lab, &a, &va1, "g.txt", 2).as_deref(),
        Some("a-staged-l2")
    );
    assert_eq!(
        show_line(&lab, &a, &va1, "g.txt", 8).as_deref(),
        Some("a-unstaged-l8")
    );
    assert_a_held_and_half_staged(&lab, &a, &m0, None);

    lab.wait_until("slow paused and fast received A v1", || {
        subs.entered.exists()
            && has_event(&kept_events(&lab, "fast"), |e| {
                e["kind"] == "version" && e["data"]["version"] == va1
            })
    });

    // 2. B lands early, C sees conflict, resolves and lands; events stream to fast.
    let m1 = publish_peer_conflict_and_land_b(&lab, &a, &b, &c, &m0, &subs);
    let m2 = resolve_and_land_c(&lab, &c, &m0, &m1, &subs);

    // Release slow: slow catches up in strict seq order with identical events to fast.
    fs::write(&subs.go, "").unwrap();
    lab.wait_until("slow catches up to M2", || {
        has_event(&kept_events(&lab, "slow"), |e| {
            e["kind"] == "landed" && e["data"]["main"] == m2
        })
    });
    wait_events_settled(&lab);
    let slow_evs = kept_events(&lab, "slow");
    let fast_evs = kept_events(&lab, "fast");
    assert_eq!(
        slow_evs, fast_evs,
        "slow and fast must receive identical logs"
    );
    let seqs: Vec<i64> = slow_evs.iter().filter_map(|e| e["seq"].as_i64()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");

    // 3. A releases holds sequentially, catches up on last release without a new landing, and lands.
    release_a_holds_catch_up_and_land(&lab, &a, &m0, &m2, &subs);
}
