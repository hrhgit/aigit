use super::*;
#[test]
fn r13_same_version_landed_twice() {
    let (repo, store, c0) = init_store("r10-r13-r22-r34-r44");

    // R-13: same version landed twice -> landing_count 1 -> 2 -> 1 -> 0, separate reverted events.
    let ch = "77777777777777777777777777777777";
    let v1 = make_version(&store, &repo, &c0, ch, "r13.txt", "one\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let t1 = repo.git(&["rev-parse", &format!("{l1}^{{tree}}")]);
    let l2 = commit_tree_parents(
        &repo,
        &t1,
        &[&l1],
        &format!("second land\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    repo.git(&["update-ref", MAIN, &l2]);
    store.done();
    let v_both = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(v_both["changes"][0]["landing_count"], 2, "R-13: {v_both}");
    assert_eq!(
        v_both["changes"][0]["latest_landed"], true,
        "R-13: {v_both}"
    );

    let rev2 = req(&store, json!({"op": "enqueue", "revert": l2}));
    assert_eq!(rev2["state"], "landed", "{rev2}");
    let v_one = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        v_one["changes"][0]["landing_count"], 1,
        "R-13 after R2: {v_one}"
    );
    assert_eq!(
        v_one["changes"][0]["latest_landed"], true,
        "R-13 after R2: {v_one}"
    );

    let rev1 = req(&store, json!({"op": "enqueue", "revert": l1}));
    assert_eq!(rev1["state"], "landed", "{rev1}");
    let v_zero = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        v_zero["changes"][0]["landing_count"], 0,
        "R-13 after R1: {v_zero}"
    );
    assert_eq!(
        v_zero["changes"][0]["latest_landed"], false,
        "R-13 after R1: {v_zero}"
    );
    let revs: Vec<String> = events_of(&store, "reverted")
        .into_iter()
        .map(|e| e["data"]["landing"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        revs,
        vec![l2.clone(), l1.clone()],
        "R-13 reverted events: {revs:?}"
    );
}
#[test]
fn r10_events_in_first_parent_order() {
    let (repo, store, _) = init_store("r10");
    // R-10(1): multi-commit forward sync with landed(L_a) BEFORE reverted(L_b) preserves trunk order.
    let cur = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch_a = "88888888888888888888888888888888";
    let ch_b = "99999999999999999999999999999999";
    let va = make_version(&store, &repo, &cur, ch_a, "a10.txt", "a\n");
    let vb = make_version(&store, &repo, &cur, ch_b, "b10.txt", "b\n");
    req(
        &store,
        json!({"op": "publish", "change": ch_a, "commit": va}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch_b, "commit": vb}),
    );
    let lb = req(
        &store,
        json!({"op": "enqueue", "change": ch_b, "version": vb}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let la = commit_file(
        &repo,
        &lb,
        "a10.txt",
        "a\n",
        &format!("land a\n\nAigit-Change: {ch_a}\nAigit-Version: {va}\n"),
    );
    let rb = commit_file(
        &repo,
        &la,
        "b10.txt",
        "",
        &format!("rev b\n\nAigit-Revert: {lb}\n"),
    );
    let seq_before = all_events(&store).last().unwrap()["seq"].as_i64().unwrap();
    repo.git(&["update-ref", MAIN, &rb]);
    store.done();
    req(&store, json!({"op": "main"}));
    let step_evs: Vec<String> = all_events(&store)
        .into_iter()
        .filter(|e| e["seq"].as_i64().unwrap() > seq_before)
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        step_evs,
        vec!["landed", "reverted"],
        "R-10(1) trunk order: {step_evs:?}"
    );
}
#[test]
fn r22_effective_base_in_trunk_order() {
    let (repo, store, _) = init_store("r22");
    // R-22: high seq v2 lands first, low seq v1 lands second -> effective_base picks v1 (trunk order).
    let base22 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch22 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let v22_1 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v1\n");
    let v22_2 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v2\n");
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_1}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_2}),
    );
    let l22_2 = req(
        &store,
        json!({"op": "enqueue", "change": ch22, "version": v22_2}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let l22_1 = commit_file(
        &repo,
        &l22_2,
        "f22.txt",
        "v1\n",
        &format!("land v1 after v2\n\nAigit-Change: {ch22}\nAigit-Version: {v22_1}\n"),
    );
    repo.git(&["update-ref", MAIN, &l22_1]);
    store.done();
    let v22_3 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v3\n");
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_3}),
    );
    let r22 = req(
        &store,
        json!({"op": "enqueue", "change": ch22, "version": v22_3}),
    );
    assert_eq!(
        r22["state"], "landed",
        "R-22 must land cleanly without conflict: {r22}"
    );
}
#[test]
fn r34_r44_mixed_and_empty_trailers() {
    let (repo, store, _) = init_store("r34-r44");
    // R-34: mixed trailers & empty trailers are Outside and counted as external=1.
    let base34 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch34 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let v34 = make_version(&store, &repo, &base34, ch34, "f34.txt", "x\n");
    req(
        &store,
        json!({"op": "publish", "change": ch34, "commit": v34}),
    );
    let mixed = commit_file(
        &repo,
        &base34,
        "m1.txt",
        "1\n",
        &format!("mixed\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Revert: {base34}\n"),
    );
    let empty_rev = commit_file(
        &repo,
        &mixed,
        "m2.txt",
        "2\n",
        &format!("empty rev\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Revert: \n"),
    );
    let empty_rb = commit_file(
        &repo,
        &empty_rev,
        "m3.txt",
        "3\n",
        &format!("empty rb\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Rollback: \n"),
    );
    // R-44: non-shared advance reports landing_outside commits newest-first!
    let err44 = req_err(&store, json!({"op": "advance", "commit": empty_rb}));
    assert_eq!(err44.code, "landing_outside", "{err44:?}");
    let commits44: Vec<&str> = err44.data["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        commits44,
        vec![empty_rb.as_str(), empty_rev.as_str(), mixed.as_str()],
        "R-44 newest-first order"
    );

    // Shared advance treats all 3 malformed commits as Outside (`external == 3`, ch34 not landed, la still live).
    req(
        &store,
        json!({"op": "advance", "commit": empty_rb, "shared": true}),
    );
    let ma34 = events_of(&store, "main_advanced").pop().unwrap();
    assert_eq!(ma34["data"]["external"], 3, "R-34 external count: {ma34}");
    let view34 = req(&store, json!({"op": "changes", "ids": [ch34]}));
    assert_eq!(
        view34["changes"][0]["landing_count"], 0,
        "R-34 ch34 must not land: {view34}"
    );
}
