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

    assert_rebuild_matches(&p.a, "scenario2-after-merge");
    verify_s2_rollback_and_rewrite(&p, &ch_a1, &ch_a2, &ch_b);
}

fn verify_s2_rollback_and_rewrite(p: &Pair, ch_a1: &str, ch_a2: &str, ch_b: &str) {
    // Rollback to `p.base` via CLI `aigit revert --to` across merge `m` must revert
    // side-branch landings `la1`, `la2` and restore `f.txt` to `p.base`.
    // Compare two kernel snapshots without a background spread closing attached
    // empty changes between the incremental read and the rebuild.
    let rb = p.a.quiet(&p.a.repo(), &["revert", "--to", &p.base]);
    assert_eq!(rb["entry"]["state"], "landed", "{rb}");
    assert_eq!(p.a.main_line("f.txt", 2), "2");
    assert_eq!(p.a.main_line("f.txt", 4), "4");
    assert_eq!(p.a.main_line("f.txt", 9), "9");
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

    // Non-descendant move of `refs/aigit/main` is still recorded as `rewritten: true` (#198).
    p.a.git(&p.a.repo(), &["update-ref", crate::common::MAIN, &p.base]);
    let ping2 = p.a.request(json!({"op": "main"}));
    assert_eq!(ping2.code, 0, "{}", ping2.out);
    let last_adv =
        p.a.events()
            .into_iter()
            .rfind(|e| e["kind"] == "main_advanced")
            .unwrap();
    assert_eq!(last_adv["data"]["rewritten"], true, "{last_adv}");
}

fn clone_same_base_center(name: &str, src: &crate::common::Lab, base: &str) -> crate::common::Lab {
    let c = crate::common::Lab::empty(name);
    std::fs::create_dir_all(c.repo()).unwrap();
    c.git(&c.repo(), &["init", "-q", "-b", "main"]);
    c.git(
        &c.repo(),
        &[
            "fetch",
            "-q",
            src.repo().to_str().unwrap(),
            "refs/heads/main:refs/remotes/a/main",
        ],
    );
    c.git(
        &c.repo(),
        &["checkout", "-q", "-B", "main", "refs/remotes/a/main"],
    );
    c.quiet(&c.repo(), &["init"]);
    assert_eq!(c.main(), base);
    c
}

fn landing_event_set(
    lab: &crate::common::Lab,
) -> std::collections::BTreeSet<(String, String, String)> {
    lab.events()
        .into_iter()
        .filter(|e| e["kind"] == "landed" || e["kind"] == "reverted")
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_string(),
                e["change"].as_str().unwrap().to_string(),
                e["data"]["main"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

struct S3Fixture {
    ch1: String,
    v1a: String,
    v1b: String,
    l1a: String,
    l1b: String,
    ch2: String,
    v2: String,
    r2: String,
}

fn setup_s3_on_b(b: &crate::common::Lab) -> S3Fixture {
    let w1 = b.connect("wb1");
    let w2 = b.connect("wb2");
    b.set_line(&w1, "f.txt", 2, "v1a");
    let v1a = b.ok(&w1, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch1 = b.change(&w1);
    b.set_line(&w1, "f.txt", 3, "v1b");
    let v1b = b.ok(&w1, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    b.set_line(&w2, "f.txt", 8, "v2");
    let v2 = b.ok(&w2, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch2 = b.change(&w2);

    assert_eq!(
        b.request(json!({"op": "enqueue", "change": ch1, "version": v1a}))
            .json["state"],
        "landed"
    );
    let l1a = b.main();
    assert_eq!(
        b.request(json!({"op": "enqueue", "change": ch1, "version": v1b}))
            .json["state"],
        "landed"
    );
    let l1b = b.main();
    assert_eq!(
        b.request(json!({"op": "enqueue", "change": ch2, "version": v2}))
            .json["state"],
        "landed"
    );
    let l2 = b.main();
    assert_eq!(
        b.request(json!({"op": "enqueue", "revert": l2})).json["state"],
        "landed"
    );
    let r2 = b.main();
    S3Fixture {
        ch1,
        v1a,
        v1b,
        l1a,
        l1b,
        ch2,
        v2,
        r2,
    }
}

// 199. Scenario 3: Landing arrives BEFORE version -> `publish` records it & emits `landed` once.
// Uses the SAME baseline & same B commits for landing-first (A) vs version-first (C),
// asserting identical snapshots + event streams, plus out-of-order multi-version publish.
#[test]
fn scenario3_landing_before_version_matches_version_first() {
    let p = Pair::new("s3-same-base");
    let c = clone_same_base_center("s3-ver-first-c", &p.a, &p.base);
    let f = setup_s3_on_b(&p.b);

    // A (landing-first): advance to r2 BEFORE receiving any versions, then publish v1b BEFORE v1a.
    assert_eq!(fetch_main(&p.a, &p.b), f.r2);
    assert_eq!(
        p.a.request(json!({"op": "advance", "commit": f.r2, "shared": true}))
            .code,
        0
    );
    assert_eq!(p.a.count("landed", None), 0);
    for (ch, v) in [(&f.ch1, &f.v1b), (&f.ch1, &f.v1a), (&f.ch2, &f.v2)] {
        fetch_version(&p.a, &p.b, ch, v);
        assert_eq!(
            p.a.request(json!({"op": "publish", "change": ch, "commit": v}))
                .code,
            0
        );
    }
    assert_eq!(
        p.a.request(json!({"op": "publish", "change": f.ch1, "commit": f.v1a}))
            .code,
        0
    );
    assert_eq!(
        (
            p.a.count("landed", Some(&f.ch1)),
            p.a.count("landed", Some(&f.ch2)),
            p.a.count("reverted", Some(&f.ch2)),
        ),
        (2, 0, 0)
    );
    assert_rebuild_matches(&p.a, "scenario3-land-first");

    // C (version-first): publish all versions first, then advance to the exact same `r2`.
    assert_eq!(fetch_main(&c, &p.b), f.r2);
    for (ch, v) in [(&f.ch1, &f.v1a), (&f.ch1, &f.v1b), (&f.ch2, &f.v2)] {
        fetch_version(&c, &p.b, ch, v);
        assert_eq!(
            c.request(json!({"op": "publish", "change": ch, "commit": v}))
                .code,
            0
        );
    }
    assert_eq!(
        c.request(json!({"op": "advance", "commit": f.r2, "shared": true}))
            .code,
        0
    );

    assert_eq!(
        crate::capture_landing_snapshot(&p.a),
        crate::capture_landing_snapshot(&c),
        "landing-first (out-of-order publish) must match version-first identically"
    );
    let view_a =
        p.a.request(json!({"op": "changes", "ids": [f.ch1, f.ch2], "with": ["landings"]}));
    assert_eq!(
        view_a.json["changes"][0]["last_landing"]["main_commit"],
        f.l1b
    );
    assert_eq!(
        view_a.json["changes"][0]["landings"][0]["main_commit"],
        f.l1a
    );
    assert_eq!(
        view_a.json["changes"][0]["landings"][1]["main_commit"],
        f.l1b
    );
    assert_eq!(view_a.json["changes"][1]["landing_count"], 0);
    assert!(view_a.json["changes"][1]["landings"][0]["reverted"].is_string());
    // Versions that are already known report both first-parent steps. A version
    // first published after its revert has no live landing to announce.
    let mut expected = landing_event_set(&p.a);
    let l2 = p.b.git(&p.b.repo(), &["rev-parse", &format!("{}^", f.r2)]);
    expected.insert(("landed".into(), f.ch2.clone(), l2));
    expected.insert(("reverted".into(), f.ch2.clone(), f.r2.clone()));
    assert_eq!(expected, landing_event_set(&c));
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

    // Strict 1st-parent ancestor (`lb`) and 2nd-parent ancestor (`la`) are also idempotent (#197).
    for anc in [&lb, &la] {
        let noop = advance_env(&p.a, json!({"commit": anc, "shared": true}), &[]);
        assert_eq!(noop.code, 0, "{}", noop.out);
        assert_eq!(noop.json["advanced"], false, "{}", noop.out);
        assert_eq!(noop.json["main"], m);
    }

    // Unrelated orphan root commit is rejected with `not_fast_forward` (#197).
    let tree =
        p.a.git(&p.a.repo(), &["rev-parse", &format!("{m}^{{tree}}")]);
    let orphan =
        p.a.git(&p.a.repo(), &["commit-tree", &tree, "-m", "orphan"]);
    let orph_err = advance_env(&p.a, json!({"commit": orphan, "shared": true}), &[]);
    assert_eq!(orph_err.code, 1, "{}", orph_err.out);
    assert_eq!(
        orph_err.json["error"], "not_fast_forward",
        "{}",
        orph_err.out
    );
    assert_eq!(p.a.main(), m);
}
