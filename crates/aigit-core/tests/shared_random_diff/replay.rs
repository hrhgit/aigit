use super::*;
pub(super) fn assert_fresh_centers_parity(
    a: &Center,
    final_tip: &str,
    a_live: &BTreeMap<String, (String, String)>,
    seed: u64,
) {
    // Fresh center 1 (version-first, one-shot advance): publish A's known versions in same seq order.
    let mut fresh = clone_fresh_center(&format!("rdiff-{seed}-fresh"), &a.repo);
    for (ch, ver) in &a.pub_order {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        fresh.fetch_from(a, &rname, &rname);
        fresh.publish_if_needed(ch, ver);
    }
    fresh.fetch_from(a, MAIN, "refs/remotes/peer/final");
    req(
        &fresh.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );
    assert_eq!(snapshot(a), snapshot(&fresh), "seed={seed}: A != fresh");
    let fresh_live = fold_events(&fresh, &format!("seed={seed} fresh"));
    assert_eq!(
        a_live, &fresh_live,
        "seed={seed}: A folded events != fresh one-shot"
    );
    compare_stepwise_events(a, final_tip, &fresh, seed);

    // Fresh center 2 (landing-first, reversed out-of-order publish).
    let mut late = clone_fresh_center(&format!("rdiff-{seed}-late"), &a.repo);
    late.fetch_from(a, MAIN, "refs/remotes/peer/final");
    req(
        &late.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );
    for (ch, ver) in a.pub_order.iter().rev() {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        late.fetch_from(a, &rname, &rname);
        late.publish_if_needed(ch, ver);
    }
    let (sa, sl) = (snapshot(a), snapshot(&late));
    assert_eq!(sa.trunk, sl.trunk, "seed={seed}: trunk != late");
    for (ch, ca) in &sa.changes {
        let cl = &sl.changes[ch];
        assert_eq!(ca["landing_count"], cl["landing_count"], "seed={seed} {ch}");
        assert_eq!(ca["last_landing"], cl["last_landing"], "seed={seed} {ch}");
        assert_eq!(ca["landings"], cl["landings"], "seed={seed} {ch}");
    }
    assert_eq!(a_live, &fold_events(&late, &format!("seed={seed} late")));

    // Fresh center 3 (R-02): initialized directly on `final_tip` BEFORE publishing versions.
    let pre_repo = Repo::new(&format!("rdiff-{seed}-preinit"));
    pre_repo.git(&[
        "fetch",
        "-q",
        a.repo.dir().to_str().unwrap(),
        &format!("{MAIN}:refs/remotes/a/main"),
    ]);
    pre_repo.git(&["checkout", "-q", "-B", "main", "refs/remotes/a/main"]);
    let pre_store =
        Store::init(&pre_repo.dir().join(".git"), &pre_repo.dir(), Some("main")).unwrap();
    let mut pre = Center {
        repo: pre_repo,
        store: pre_store,
        published: BTreeSet::new(),
        pub_order: Vec::new(),
    };
    assert_eq!(
        req(&pre.store, json!({"op": "events", "since": 0}))["events"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "seed={seed}: fresh init on preexisting history must emit 0 events"
    );
    for (ch, ver) in &a.pub_order {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        pre.fetch_from(a, &rname, &rname);
        pre.publish_if_needed(ch, ver);
    }
    assert_eq!(snapshot(a), snapshot(&pre), "seed={seed}: A != preinit");
    assert_eq!(a_live, &fold_events(&pre, &format!("seed={seed} preinit")));
}

fn landing_events(center: &Center) -> Vec<Value> {
    all_history_events(center)
        .into_iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .map(|e| json!([e["kind"], e["change"], e["data"]]))
        .collect()
}

fn all_history_events(center: &Center) -> Vec<Value> {
    req(
        &center.store,
        json!({"op":"events", "since":0, "limit":1000}),
    )["events"]
        .as_array()
        .unwrap()
        .clone()
}

fn compare_stepwise_events(a: &Center, tip: &str, fresh: &Center, seed: u64) {
    let mut steps = clone_fresh_center(&format!("stepwise-{seed}"), &a.repo);
    for (ch, ver) in &a.pub_order {
        let r = format!("refs/aigit/v/{ch}/{ver}");
        steps.fetch_from(a, &r, &r);
        steps.publish_if_needed(ch, ver);
    }
    steps.fetch_from(a, MAIN, "refs/remotes/peer/final");
    let commits = steps.repo.git(&[
        "rev-list",
        "--first-parent",
        "--reverse",
        &format!("{}..{tip}", steps.main()),
    ]);
    for commit in commits.lines() {
        req(
            &steps.store,
            json!({"op":"advance", "commit":commit, "shared":true}),
        );
    }
    assert_eq!(
        landing_events(&steps),
        landing_events(fresh),
        "seed={seed} stepwise vs one observation"
    );
}
