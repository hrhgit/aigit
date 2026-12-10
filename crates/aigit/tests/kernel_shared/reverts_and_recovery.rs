//! Scenarios 4, 5, 7, and 8:
//! - `q1_double_land_fixed_keeps_shared` & `q1_post_merge_human_revert_still_reverts`
//!   plus commit-level `enqueue revert`;
//! - Remote revert & multi-line rollback via shared trunk (`reverted` event parity);
//! - Crash recovery (`advance_ref`, `reconcile_mid_batch`, `after_main`);
//! - Full rebuild parity after clearing landing/revert tables and `meta.last_main`.
use crate::{
    Pair, advance_env, assert_rebuild_matches, fetch_main, fetch_version, land_line,
    land_lines_from_current_base, make_merge_commit,
};
use serde_json::{Value, json};

// 200, 202. Scenario 4a: `CounterQuestions.lean` `q1_double_land_fixed_keeps_shared` &
// `q1_post_merge_human_revert_still_reverts`.
// A lands v1 (`la`) + follow-up v2 (`la2`); B lands v1 (`lb`), loses race, reverts `lb` (`rb`),
// merges (`p1=la2, p2=rb`). Both centers keep v1 live; later human revert of `la` reverts v1.
#[test]
fn scenario4_q1_double_land_self_revert_keeps_live_and_post_merge_revert_reverts() {
    let p = Pair::new("s4-q1");
    let (ch1, v1, la) = land_line(&p.a, "wa1", 2, "v1-text");
    // Close ch1 as `landed` on A so we also verify reopening on post-merge revert.
    assert_eq!(
        p.a.request(json!({"op": "close", "change": ch1, "reason": "landed"}))
            .code,
        0
    );
    // A lands a second change touching another line (mirroring `q1Acts` advancing A's trunk).
    let (_ch2, _v2, la2) = land_line(&p.a, "wa2", 9, "v2-text");

    // B receives v1 and lands it locally with a distinct landing commit `lb`.
    fetch_version(&p.b, &p.a, &ch1, &v1);
    assert_eq!(
        p.b.request(json!({"op": "publish", "change": ch1, "commit": v1}))
            .code,
        0
    );
    let enq_b = p.b.request(json!({
        "op": "enqueue",
        "change": ch1,
        "version": v1,
        "message": "b lands v1 independently",
    }));
    assert_eq!(enq_b.json["state"], "landed", "{}", enq_b.out);
    let lb = p.b.main();
    assert_ne!(la, lb);

    // B loses the race and reverts its own `lb` (`rb`).
    let rev_b = p.b.request(json!({"op": "enqueue", "revert": lb}));
    assert_eq!(rev_b.json["state"], "landed", "{}", rev_b.out);
    let rb = p.b.main();

    // Merge commit: first parent = A's trunk (`la2`), second parent = B's trunk (`rb`).
    let b_tip = fetch_main(&p.a, &p.b);
    assert_eq!(b_tip, rb);
    let m = make_merge_commit(&p.a, &la2, &rb, "merge b self-revert onto a");

    // Both A and B advance(shared: true) to `m`.
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": m, "shared": true}))
            .code,
        0
    );
    let a_tip = fetch_main(&p.b, &p.a);
    assert_eq!(a_tip, m);
    assert_eq!(
        p.b.request(json!({"op": "advance", "commit": m, "shared": true}))
            .code,
        0
    );

    // Both centers STILL recognize v1 as LIVE (same-batch revert of `lb` does not touch `la`).
    for (label, lab) in [("A", &p.a), ("B", &p.b)] {
        let view = lab.request(json!({"op": "changes", "ids": [ch1], "with": ["landings"]}));
        assert_eq!(view.code, 0, "{label}: {}", view.out);
        assert_eq!(
            view.json["changes"][0]["landing_count"], 1,
            "{label}: v1 must stay live after same-batch self-revert: {}",
            view.out
        );
        assert_eq!(view.json["changes"][0]["latest_landed"], true);
        assert_eq!(view.json["changes"][0]["landings"][0]["main_commit"], la);
        assert_rebuild_matches(lab, &format!("s4-q1-live-{label}"));
    }
    assert_eq!(
        p.a.request(json!({"op": "changes", "ids": [ch1]})).json["changes"][0]["state"],
        "closed"
    );

    // Commit-level revert request on `lb` (already reverted by `rb`) is rejected as `reverted`.
    let dup = p.a.request(json!({"op": "enqueue", "revert": lb}));
    assert_eq!(dup.code, 1, "{}", dup.out);
    assert_eq!(dup.json["error"], "reverted", "{}", dup.out);

    // Post-merge human revert of `la` (`q1_post_merge_human_revert_still_reverts`).
    let hr = p.a.request(json!({"op": "enqueue", "revert": la}));
    assert_eq!(hr.code, 0, "{}", hr.out);
    assert_eq!(hr.json["state"], "landed", "{}", hr.out);
    let after_hr = p.a.main();
    assert_eq!(fetch_main(&p.b, &p.a), after_hr);
    assert_eq!(
        p.b.request(json!({"op": "advance", "commit": after_hr, "shared": true}))
            .code,
        0
    );

    for (label, lab) in [("A", &p.a), ("B", &p.b)] {
        let view = lab.request(json!({"op": "changes", "ids": [ch1], "with": ["landings"]}));
        assert_eq!(
            view.json["changes"][0]["landing_count"], 0,
            "{label}: human revert of la must mark v1 reverted: {}",
            view.out
        );
        assert_eq!(view.json["changes"][0]["latest_landed"], false);
        assert_eq!(view.json["changes"][0]["state"], "open");
        assert_rebuild_matches(lab, &format!("s4-q1-reverted-{label}"));
    }
}

// 200, 202. Scenario 4b: Both machines land v1 without self-reverting and merge;
// human reverts the 2nd-parent landing commit `lb` -> version becomes reverted,
// while commit-level `enqueue revert` still accepts `la` (unreverted commit).
#[test]
fn scenario4_double_land_clean_merge_and_commit_level_revert_request() {
    let p = Pair::new("s4-double-clean");
    let (ch1, v1, la) = land_line(&p.a, "wa1", 2, "v1-text");
    fetch_version(&p.b, &p.a, &ch1, &v1);
    assert_eq!(
        p.b.request(json!({"op": "publish", "change": ch1, "commit": v1}))
            .code,
        0
    );
    let enq_b = p.b.request(json!({
        "op": "enqueue",
        "change": ch1,
        "version": v1,
        "message": "b lands v1 clean",
    }));
    assert_eq!(enq_b.json["state"], "landed", "{}", enq_b.out);
    let lb = p.b.main();
    assert_ne!(la, lb);

    let b_tip = fetch_main(&p.a, &p.b);
    assert_eq!(b_tip, lb);
    let m = make_merge_commit(&p.a, &la, &lb, "merge both v1 landings");
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": m, "shared": true}))
            .code,
        0
    );

    // One live landing record for v1 (not two).
    let view =
        p.a.request(json!({"op": "changes", "ids": [ch1], "with": ["landings"]}));
    assert_eq!(view.json["changes"][0]["landing_count"], 1, "{}", view.out);
    assert_eq!(
        view.json["changes"][0]["landings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Revert the side-branch commit `lb` by commit SHA (recognized via `trunk_landings`).
    let rev_lb = p.a.request(json!({"op": "enqueue", "revert": lb}));
    assert_eq!(rev_lb.code, 0, "{}", rev_lb.out);
    assert_eq!(rev_lb.json["state"], "landed", "{}", rev_lb.out);
    let after_lb =
        p.a.request(json!({"op": "changes", "ids": [ch1], "with": ["landings"]}));
    assert_eq!(after_lb.json["changes"][0]["landing_count"], 0);
    assert_eq!(p.a.count("reverted", Some(&ch1)), 1);

    // Commit-level check: `la` itself was not directly reverted, so `enqueue revert la` is
    // still accepted (does NOT reject as `reverted`), and emits no duplicate `reverted` event.
    let rev_la = p.a.request(json!({"op": "enqueue", "revert": la}));
    assert_eq!(rev_la.code, 0, "{}", rev_la.out);
    assert_eq!(p.a.count("reverted", Some(&ch1)), 1);
    assert_rebuild_matches(&p.a, "s4-double-clean-after-reverts");
}

// 201, 202. Scenario 5: Remote single revert and remote multi-line rollback arrive via `advance(shared: true)`.
// Landings become reverted, `landed`-closed changes reopen, and `reverted` event keys match local revert.
#[test]
fn scenario5_remote_revert_and_rollback_reopen_and_match_local_event_shape() {
    let p = Pair::new("s5-remote-rev");
    // Baseline: capture exact key set of a local `reverted` event on a fresh change on B.
    let (ch_ref, _vr, lr) = land_line(&p.b, "wref", 1, "ref-line");
    assert_eq!(
        p.b.request(json!({"op": "close", "change": ch_ref, "reason": "landed"}))
            .code,
        0
    );
    assert_eq!(
        p.b.request(json!({"op": "enqueue", "revert": lr})).json["state"],
        "landed"
    );
    let local_rev_ev =
        p.b.events()
            .into_iter()
            .find(|e| e["kind"] == "reverted" && e["change"] == ch_ref)
            .unwrap();
    let local_keys: Vec<String> = local_rev_ev["data"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();

    // Sync baseline onto A, then land ch1, ch2, ch3 on B and bring them into A.
    let b0 = fetch_main(&p.a, &p.b);
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": b0, "shared": true}))
            .code,
        0
    );
    let landed = land_lines_from_current_base(
        &p.b,
        &[("wb1", 2, "one"), ("wb2", 5, "two"), ("wb3", 8, "three")],
    );
    let (ch1, v1, l1) = landed[0].clone();
    let before_rb = l1.clone();
    let (ch2, v2, _l2) = landed[1].clone();
    let (ch3, v3, l3) = landed[2].clone();

    let b1 = fetch_main(&p.a, &p.b);
    for (ch, v) in [(&ch1, &v1), (&ch2, &v2), (&ch3, &v3)] {
        fetch_version(&p.a, &p.b, ch, v);
        assert_eq!(
            p.a.request(json!({"op": "publish", "change": ch, "commit": v}))
                .code,
            0
        );
    }
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": b1, "shared": true}))
            .code,
        0
    );
    for ch in [&ch1, &ch2, &ch3] {
        assert_eq!(
            p.a.request(json!({"op": "close", "change": ch, "reason": "landed"}))
                .code,
            0
        );
    }

    // B performs a multi-line rollback to `before_rb` (reverts ch2 and ch3) and a single revert of l1.
    let rb = p.b.request(json!({
        "op": "enqueue",
        "to": before_rb,
        "expect": {"main": l3},
    }));
    assert_eq!(rb.json["state"], "landed", "{}", rb.out);
    let rb_commit = p.b.main();
    let rev1 = p.b.request(json!({"op": "enqueue", "revert": l1}));
    assert_eq!(rev1.json["state"], "landed", "{}", rev1.out);
    let rev1_commit = p.b.main();

    // A fetches and advances(shared: true) across both remote rollback and remote revert.
    let b2 = fetch_main(&p.a, &p.b);
    assert_eq!(b2, rev1_commit);
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": b2, "shared": true}))
            .code,
        0
    );

    let view =
        p.a.request(json!({"op": "changes", "ids": [ch1, ch2, ch3], "with": ["landings"]}));
    for idx in 0..3 {
        assert_eq!(view.json["changes"][idx]["state"], "open", "{}", view.out);
        assert_eq!(
            view.json["changes"][idx]["landing_count"], 0,
            "{}",
            view.out
        );
    }

    // Check `reverted` event fields match local revert shape and carry expected fields.
    let a_revs: Vec<Value> =
        p.a.events()
            .into_iter()
            .filter(|e| e["kind"] == "reverted")
            .collect();
    assert_eq!(a_revs.len(), 3, "{a_revs:?}");
    for ev in &a_revs {
        let keys: Vec<String> = ev["data"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys, local_keys,
            "reverted event keys must match local: {ev}"
        );
        assert_eq!(ev["data"]["reopened"], true, "{ev}");
        assert!(ev["data"]["who"].is_object(), "{ev}");
    }
    assert!(
        a_revs
            .iter()
            .filter(|e| e["data"]["main"] == rb_commit.as_str())
            .count()
            == 2
    );
    assert!(
        a_revs
            .iter()
            .any(|e| e["change"] == ch1 && e["data"]["main"] == rev1_commit.as_str())
    );
    assert_rebuild_matches(&p.a, "scenario5-remote-revert-and-rollback");
}

// 202. Scenario 7: Crash recovery at `advance_ref`, `reconcile_mid_batch`, and `after_main`.
// Next command reconciles completely with zero duplicate or missing events.
#[test]
fn scenario7_crash_recovery_during_shared_advance_and_mid_batch() {
    for fp in ["advance_ref", "reconcile_mid_batch", "after_main"] {
        let p = Pair::new(&format!("s7-{fp}"));
        let landed = land_lines_from_current_base(
            &p.b,
            &[("wb1", 2, "one"), ("wb2", 5, "two"), ("wb3", 8, "three")],
        );
        let (ch1, v1, l1) = landed[0].clone();
        let (ch2, v2, l2) = landed[1].clone();
        let (ch3, v3, l3) = landed[2].clone();

        let b_main = fetch_main(&p.a, &p.b);
        assert_eq!(b_main, l3);
        for (ch, v) in [(&ch1, &v1), (&ch2, &v2), (&ch3, &v3)] {
            fetch_version(&p.a, &p.b, ch, v);
            assert_eq!(
                p.a.request(json!({"op": "publish", "change": ch, "commit": v}))
                    .code,
                0
            );
        }

        let killed = advance_env(
            &p.a,
            json!({"commit": b_main, "shared": true}),
            &[("AIGIT_FAILPOINT", fp)],
        );
        assert_eq!(killed.code, 86, "{fp}: {} {}", killed.out, killed.err);
        assert_eq!(p.a.main(), b_main, "{fp}: ref must already be at b_main");

        // Next ordinary request reconciles and completes cleanly.
        let view =
            p.a.request(json!({"op": "changes", "ids": [ch1, ch2, ch3], "with": ["landings"]}));
        assert_eq!(view.code, 0, "{fp}: {}", view.out);
        for (idx, exp) in [(0, &l1), (1, &l2), (2, &l3)] {
            assert_eq!(
                view.json["changes"][idx]["landing_count"], 1,
                "{fp} idx={idx}: {}",
                view.out
            );
            assert_eq!(
                view.json["changes"][idx]["landings"][0]["main_commit"],
                exp.as_str()
            );
        }
        let landed_commits: Vec<String> =
            p.a.events()
                .into_iter()
                .filter(|e| e["kind"] == "landed")
                .map(|e| e["data"]["main"].as_str().unwrap().to_string())
                .collect();
        assert_eq!(
            landed_commits,
            vec![l1, l2, l3],
            "{fp}: events must not duplicate or drop"
        );
        assert_eq!(
            p.a.events()
                .into_iter()
                .filter(|e| e["kind"] == "main_advanced")
                .count(),
            1,
            "{fp}: main_advanced must be emitted exactly once"
        );
        assert_rebuild_matches(&p.a, &format!("s7-{fp}"));
    }
}
