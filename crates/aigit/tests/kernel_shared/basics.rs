//! Scenarios 1, 2, 3, and 6:
//! - Fast-forward `advance(shared: true)` vs non-shared `landing_outside`;
//! - Side-branch merge keeping 2nd-parent landings live + rollback across merge;
//! - Landing arrives before version (`publish` promotes pending landing once) vs version-first;
//! - Error & idempotency contracts for `advance(shared: true)`.
use crate::{
    Pair, advance_env, assert_rebuild_matches, fetch_main, fetch_version, land_line,
    land_lines_from_current_base, make_merge_commit,
};
use serde_json::{Value, json};

// 197. Scenario 1: B lands multiple times; A fetches & `advance(shared: true)` fast-forwards.
// Without `shared`, the same commits are refused with `landing_outside`.
#[test]
fn scenario1_fast_forward_shared_vs_landing_outside() {
    let p = Pair::new("s1-ff");
    let landed = land_lines_from_current_base(&p.b, &[("wb1", 2, "b-two"), ("wb2", 8, "b-eight")]);
    let (ch1, v1, l1) = landed[0].clone();
    let (ch2, v2, l2) = landed[1].clone();

    let b_main = fetch_main(&p.a, &p.b);
    assert_eq!(b_main, l2);
    fetch_version(&p.a, &p.b, &ch1, &v1);
    fetch_version(&p.a, &p.b, &ch2, &v2);

    // Publish both versions into A first so A knows both changes.
    assert_eq!(
        p.a.request(json!({"op": "publish", "change": ch1, "commit": v1}))
            .code,
        0
    );
    assert_eq!(
        p.a.request(json!({"op": "publish", "change": ch2, "commit": v2}))
            .code,
        0
    );

    // Without `shared`, `advance` still rejects commits carrying landing trailers.
    let refused = p.a.request(json!({"op": "advance", "commit": b_main}));
    assert_eq!(refused.code, 1, "{}", refused.out);
    assert_eq!(refused.json["error"], "landing_outside", "{}", refused.out);
    assert_eq!(p.a.main(), p.base);

    // With `shared: true`, A advances cleanly, records both landings, emits `landed` in order.
    let adv = p.a.request(json!({
        "op": "advance",
        "commit": b_main,
        "shared": true,
        "expect": {"main": p.base},
    }));
    assert_eq!(adv.code, 0, "{}", adv.out);
    assert_eq!(adv.json["advanced"], true);
    assert_eq!(adv.json["merged"], false);
    assert_eq!(adv.json["main"], b_main);
    assert_eq!(p.a.main(), b_main);

    let view =
        p.a.request(json!({"op": "changes", "ids": [ch1, ch2], "with": ["landings"]}));
    assert_eq!(view.code, 0, "{}", view.out);
    assert_eq!(view.json["changes"][0]["landing_count"], 1);
    assert_eq!(view.json["changes"][0]["landings"][0]["main_commit"], l1);
    assert_eq!(view.json["changes"][1]["landing_count"], 1);
    assert_eq!(view.json["changes"][1]["landings"][0]["main_commit"], l2);

    let landed_order: Vec<String> =
        p.a.events()
            .into_iter()
            .filter(|e| e["kind"] == "landed")
            .map(|e| e["data"]["main"].as_str().unwrap().to_string())
            .collect();
    assert_eq!(landed_order, vec![l1, l2]);
}

// 198, 202. Scenario 2 (+ Scenario 8 rebuild check + rollback across merge):
// A and B each land non-conflicting changes; merge commit has p1=B, p2=A.
// A runs `advance(shared: true)` -> A's side-branch landings stay live, next reconcile is NOT rewritten.
#[test]
fn scenario2_side_branch_merge_keeps_second_parent_landings_and_rollback_finds_them() {
    let p = Pair::new("s2-merge");
    let (ch_a1, _va1, la1) = land_line(&p.a, "wa1", 2, "a-line2");
    let (ch_a2, _va2, la2) = land_line(&p.a, "wa2", 4, "a-line4");
    let (ch_b, vb, lb) = land_line(&p.b, "wb1", 9, "b-line9");

    let b_main = fetch_main(&p.a, &p.b);
    assert_eq!(b_main, lb);
    fetch_version(&p.a, &p.b, &ch_b, &vb);
    assert_eq!(
        p.a.request(json!({"op": "publish", "change": ch_b, "commit": vb}))
            .code,
        0
    );

    // First parent = B's line, second parent = A's main (`la2`).
    let m = make_merge_commit(&p.a, &b_main, &la2, "merge a onto b");
    let adv =
        p.a.request(json!({"op": "advance", "commit": m, "shared": true}));
    assert_eq!(adv.code, 0, "{}", adv.out);
    assert_eq!(adv.json["advanced"], true);
    assert_eq!(adv.json["merged"], false);
    assert_eq!(adv.json["main"], m);

    // All three landings (including A's two on the 2nd parent) are live.
    let view = p.a.request(json!({
        "op": "changes",
        "ids": [ch_a1, ch_a2, ch_b],
        "with": ["landings"],
    }));
    assert_eq!(view.code, 0, "{}", view.out);
    for (idx, expected_mc) in [(0, &la1), (1, &la2), (2, &lb)] {
        assert_eq!(
            view.json["changes"][idx]["landing_count"], 1,
            "{}",
            view.out
        );
        assert_eq!(
            view.json["changes"][idx]["landings"][0]["main_commit"],
            expected_mc.as_str()
        );
    }

    // No duplicate `landed` events for A's already-known landings; `rewritten` is false.
    assert_eq!(p.a.count("landed", Some(&ch_a1)), 1);
    assert_eq!(p.a.count("landed", Some(&ch_a2)), 1);
    assert_eq!(p.a.count("landed", Some(&ch_b)), 1);
    let main_advs: Vec<Value> =
        p.a.events()
            .into_iter()
            .filter(|e| e["kind"] == "main_advanced")
            .collect();
    assert_eq!(
        main_advs.last().unwrap()["data"]["rewritten"],
        false,
        "{main_advs:?}"
    );

    // Next command reconciles cleanly without rewriting.
    let before_adv_count = main_advs.len();
    let ping = p.a.request(json!({"op": "main"}));
    assert_eq!(ping.code, 0, "{}", ping.out);
    let after_adv_count =
        p.a.events()
            .into_iter()
            .filter(|e| e["kind"] == "main_advanced")
            .count();
    assert_eq!(after_adv_count, before_adv_count);

    // Scenario 8: clearing tables + `last_main` rebuilds row-for-row identical state.
    assert_rebuild_matches(&p.a, "scenario2-after-merge");

    // Rollback to `p.base` across merge `m` must also include side-branch landings `la1`, `la2`.
    let rb = p.a.request(json!({
        "op": "enqueue",
        "to": p.base,
        "expect": {"main": m},
    }));
    assert_eq!(rb.code, 0, "{}", rb.out);
    assert_eq!(rb.json["state"], "landed", "{}", rb.out);
    let view_after =
        p.a.request(json!({"op": "changes", "ids": [ch_a1, ch_a2, ch_b]}));
    for idx in 0..3 {
        assert_eq!(
            view_after.json["changes"][idx]["landing_count"], 0,
            "rollback across merge must revert landing {idx}: {}",
            view_after.out
        );
    }
    assert_rebuild_matches(&p.a, "scenario2-after-rollback");
}

// 199. Scenario 3: Landing arrives BEFORE version -> `publish` records it & emits `landed` once.
// Same outcome as version-first, including when a revert also arrived before the version.
#[test]
fn scenario3_landing_before_version_matches_version_first() {
    let p_land_first = Pair::new("s3-land-first");
    let (ch1, v1, l1) = land_line(&p_land_first.b, "wb1", 2, "v1");
    let (ch2, v2, l2) = land_line(&p_land_first.b, "wb2", 8, "v2");
    let rev2 = p_land_first
        .b
        .request(json!({"op": "enqueue", "revert": l2}));
    assert_eq!(rev2.json["state"], "landed", "{}", rev2.out);
    let r2 = p_land_first.b.main();

    // A fetches B's main and advances BEFORE receiving v1 or v2.
    let b_main = fetch_main(&p_land_first.a, &p_land_first.b);
    assert_eq!(b_main, r2);
    let adv = p_land_first
        .a
        .request(json!({"op": "advance", "commit": b_main, "shared": true}));
    assert_eq!(adv.code, 0, "{}", adv.out);
    assert_eq!(p_land_first.a.count("landed", None), 0);

    // Now fetch & publish v1 and v2 on A.
    fetch_version(&p_land_first.a, &p_land_first.b, &ch1, &v1);
    fetch_version(&p_land_first.a, &p_land_first.b, &ch2, &v2);
    let pub1 = p_land_first
        .a
        .request(json!({"op": "publish", "change": ch1, "commit": v1}));
    assert_eq!(pub1.code, 0, "{}", pub1.out);
    assert_eq!(pub1.json["latest_landed"], true, "{}", pub1.out);
    assert_eq!(pub1.json["landing_count"], 1, "{}", pub1.out);
    assert_eq!(p_land_first.a.count("landed", Some(&ch1)), 1);

    // Re-publishing v1 is idempotent and does NOT emit a second `landed`.
    let pub1_again = p_land_first
        .a
        .request(json!({"op": "publish", "change": ch1, "commit": v1}));
    assert_eq!(pub1_again.code, 0, "{}", pub1_again.out);
    assert_eq!(p_land_first.a.count("landed", Some(&ch1)), 1);

    // Publishing v2 promotes both the landing (`l2`) and its prior revert (`r2`).
    let pub2 = p_land_first
        .a
        .request(json!({"op": "publish", "change": ch2, "commit": v2}));
    assert_eq!(pub2.code, 0, "{}", pub2.out);
    assert_eq!(pub2.json["latest_landed"], false, "{}", pub2.out);
    assert_eq!(pub2.json["landing_count"], 0, "{}", pub2.out);
    assert_eq!(p_land_first.a.count("landed", Some(&ch2)), 1);
    assert_eq!(p_land_first.a.count("reverted", Some(&ch2)), 1);
    assert_rebuild_matches(&p_land_first.a, "scenario3-land-first");

    // Version-first comparison on a second center C fetching from the same B.
    let c = Pair::new("s3-ver-first");
    let landed_b = land_lines_from_current_base(&c.b, &[("wb1", 2, "v1"), ("wb2", 8, "v2")]);
    let (ch1_b, v1_b, l1_b) = landed_b[0].clone();
    let (ch2_b, v2_b, l2_b) = landed_b[1].clone();
    assert_eq!(
        c.b.request(json!({"op": "enqueue", "revert": l2_b})).json["state"],
        "landed"
    );
    let b_main2 = fetch_main(&c.a, &c.b);
    fetch_version(&c.a, &c.b, &ch1_b, &v1_b);
    fetch_version(&c.a, &c.b, &ch2_b, &v2_b);
    assert_eq!(
        c.a.request(json!({"op": "publish", "change": ch1_b, "commit": v1_b}))
            .code,
        0
    );
    assert_eq!(
        c.a.request(json!({"op": "publish", "change": ch2_b, "commit": v2_b}))
            .code,
        0
    );
    let adv2 =
        c.a.request(json!({"op": "advance", "commit": b_main2, "shared": true}));
    assert_eq!(adv2.code, 0, "{}", adv2.out);

    let view1 = p_land_first
        .a
        .request(json!({"op": "changes", "ids": [ch1, ch2], "with": ["landings"]}));
    let view2 =
        c.a.request(json!({"op": "changes", "ids": [ch1_b, ch2_b], "with": ["landings"]}));
    assert_eq!(
        view1.json["changes"][0]["landing_count"],
        view2.json["changes"][0]["landing_count"]
    );
    assert_eq!(
        view1.json["changes"][1]["landing_count"],
        view2.json["changes"][1]["landing_count"]
    );
    assert_eq!(view1.json["changes"][0]["landings"][0]["main_commit"], l1);
    assert_eq!(view2.json["changes"][0]["landings"][0]["main_commit"], l1_b);
    assert!(view1.json["changes"][1]["landings"][0]["reverted"].is_string());
    assert!(view2.json["changes"][1]["landings"][0]["reverted"].is_string());
}

// 197. Scenario 6: `advance(shared: true)` edge cases:
// non-descendant (`not_fast_forward`), `expect.main` mismatch (`changed`),
// repeated same commit (idempotent no-op), `shared` + `merge` (`usage`), bad type (`usage`).
#[test]
fn scenario6_shared_advance_errors_and_idempotency() {
    let p = Pair::new("s6-errors");
    let (_ch_a, _va, la) = land_line(&p.a, "wa", 2, "a-only");
    let (_ch_b, _vb, lb) = land_line(&p.b, "wb", 8, "b-only");
    let b_main = fetch_main(&p.a, &p.b);
    assert_eq!(b_main, lb);

    // Non-descendant: `lb` is NOT a descendant of `la`.
    let nff = advance_env(&p.a, json!({"commit": b_main, "shared": true}), &[]);
    assert_eq!(nff.code, 1, "{}", nff.out);
    assert_eq!(nff.json["error"], "not_fast_forward", "{}", nff.out);
    assert_eq!(nff.json["data"]["main"], la);

    // `expect.main` mismatch (`changed`).
    let m = make_merge_commit(&p.a, &b_main, &la, "merge");
    let chg = advance_env(
        &p.a,
        json!({"commit": m, "shared": true, "expect": {"main": lb}}),
        &[],
    );
    assert_eq!(chg.code, 1, "{}", chg.out);
    assert_eq!(chg.json["error"], "changed", "{}", chg.out);
    assert_eq!(chg.json["data"]["main"], la);

    // `shared: true` + `merge: true` -> `usage`.
    let both = advance_env(
        &p.a,
        json!({"commit": m, "shared": true, "merge": true}),
        &[],
    );
    assert_eq!(both.code, 1, "{}", both.out);
    assert_eq!(both.json["error"], "usage", "{}", both.out);

    // Wrong JSON type for `shared` -> `usage`.
    let bad_ty = advance_env(&p.a, json!({"commit": m, "shared": "yes"}), &[]);
    assert_eq!(bad_ty.code, 1, "{}", bad_ty.out);
    assert_eq!(bad_ty.json["error"], "usage", "{}", bad_ty.out);

    // Valid advance to `m`, then repeating the exact same request is an idempotent no-op.
    let first = advance_env(
        &p.a,
        json!({"commit": m, "shared": true, "expect": {"main": la}}),
        &[],
    );
    assert_eq!(first.code, 0, "{}", first.out);
    assert_eq!(first.json["advanced"], true);
    let ev_count = p.a.events().len();

    let second = advance_env(
        &p.a,
        json!({"commit": m, "shared": true, "expect": {"main": la}}),
        &[],
    );
    assert_eq!(second.code, 0, "{}", second.out);
    assert_eq!(second.json["advanced"], false);
    assert_eq!(second.json["merged"], false);
    assert_eq!(second.json["main"], m);
    assert_eq!(
        p.a.events().len(),
        ev_count,
        "idempotent repeat emits no events"
    );
}
