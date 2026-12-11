use super::*;
#[test]
fn r02_and_r03_init_scans_preexisting_history_and_never_writes_negative_step() {
    let repo = Repo::new("r02-r03");
    let c0 = repo.commit("c0");
    let ch_pre = "11111111111111111111111111111111";
    let v_pre = commit_file(
        &repo,
        &c0,
        "pre.txt",
        "pre\n",
        &format!("v_pre\n\nAigit-Change: {ch_pre}\n"),
    );
    let l_pre = commit_file(
        &repo,
        &c0,
        "pre.txt",
        "pre\n",
        &format!("land pre\n\nAigit-Change: {ch_pre}\nAigit-Version: {v_pre}\n"),
    );
    let c_after = commit_file(&repo, &l_pre, "after.txt", "after\n", "after");
    repo.git(&["update-ref", "refs/heads/main", &c_after]);
    repo.git(&["checkout", "-q", "-f", "main"]);

    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    // R-02: pre-init landing must be promoted on publish with 1 landed event!
    let pub_r = req(
        &store,
        json!({"op": "publish", "change": ch_pre, "commit": v_pre}),
    );
    assert_eq!(pub_r["landing_count"], 1, "{pub_r}");
    assert_eq!(pub_r["latest_landed"], true, "{pub_r}");
    assert_eq!(events_of(&store, "landed").len(), 1);

    // R-03: side-branch merge forking BEFORE `c_after` (at `c0`) must never produce negative steps.
    let side = commit_file(&repo, &c0, "side.txt", "side\n", "side");
    let t_after = repo.git(&["rev-parse", &format!("{c_after}^{{tree}}")]);
    let merged = commit_tree_parents(&repo, &t_after, &[&side, &c_after], "merge");
    let adv = req(
        &store,
        json!({"op": "advance", "commit": merged, "shared": true}),
    );
    assert_eq!(adv["advanced"], true, "{adv}");

    let db = Connection::open(store.dir.join("state.db")).unwrap();
    let min_step: i64 = db
        .query_row("SELECT MIN(step_no) FROM trunk_landings", [], |r| r.get(0))
        .unwrap();
    let trunk_step: i64 = db
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='trunk_step'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(min_step >= 1, "negative/zero step_no: {min_step}");
    assert!(trunk_step >= 1, "negative/zero trunk_step: {trunk_step}");
}

#[test]
fn r04_and_r05_per_commit_events_on_replacement_and_reverted_main_commit() {
    let (repo, store, c0) = init_store("r04-r05");
    let ch = "22222222222222222222222222222222";
    let v1 = make_version(&store, &repo, &c0, ch, "a.txt", "v1\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1_entry = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    let l1 = l1_entry["candidate"].as_str().unwrap().to_string();

    // Same-reconcile R1(L1) -> L2(v1): net version count stays 1, but landing commit changed L1 -> L2.
    let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
    let r1 = commit_tree_parents(
        &repo,
        &t0,
        &[&l1],
        &format!("revert l1\n\nAigit-Revert: {l1}\n"),
    );
    let t_v1 = repo.git(&["rev-parse", &format!("{v1}^{{tree}}")]);
    let l2 = commit_tree_parents(
        &repo,
        &t_v1,
        &[&r1],
        &format!("reland v1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );

    let evs: Vec<(String, Value)> = all_events(&store)
        .into_iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .map(|e| (e["kind"].as_str().unwrap().to_string(), e["data"].clone()))
        .collect();
    assert_eq!(
        evs.len(),
        3,
        "expected landed(L1), reverted(L1), landed(L2): {evs:?}"
    );
    assert_eq!(evs[0].0, "landed");
    assert_eq!(evs[0].1["main"], l1);
    assert_eq!(evs[1].0, "reverted");
    assert_eq!(evs[1].1["landing"], l1);
    assert_eq!(evs[1].1["main"], r1);
    assert_eq!(evs[2].0, "landed");
    assert_eq!(evs[2].1["main"], l2);
}

#[test]
fn r06_r11_r12_reopen_on_any_live_landing_loss_known_or_pending() {
    let (repo, store, c0) = init_store("r06-r11-r12");
    let ch = "33333333333333333333333333333333";
    let v1 = make_version(&store, &repo, &c0, ch, "a.txt", "v1\n");
    let v2 = make_version(&store, &repo, &c0, ch, "b.txt", "v2\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();

    // Bring in a pending landing L2 of unpublished v2 on top of L1, then close as "landed".
    let l2 = commit_file(
        &repo,
        &l1,
        "b.txt",
        "v2\n",
        &format!("pending l2\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    // R-06(1A): reverting pending L2 must reopen `ch` even though L1 is still live and v2 is unpublished!
    assert_eq!(
        req_err(&store, json!({"op":"enqueue", "revert":l2})).code,
        "not_found"
    );
    let r2 = commit_file(
        &repo,
        &l2,
        "b.txt",
        "",
        &format!("undo\n\nAigit-Revert: {l2}"),
    );
    req(&store, json!({"op":"advance", "commit":r2, "shared":true}));
    let view = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        view["changes"][0]["state"], "open",
        "R-06(1A) must reopen: {view}"
    );

    // R-11: publish v2, land it (now L1 and L3 both live), close as landed, revert L1 -> must reopen!
    req(&store, json!({"op": "publish", "change": ch, "commit": v2}));
    let l3 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v2}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );
    let r1 = req(&store, json!({"op": "enqueue", "revert": l1}));
    assert_eq!(r1["state"], "landed", "{r1}");
    // R-09: reverting known L1 must NOT count as `external: 1` in `main_advanced`!
    let ma = events_of(&store, "main_advanced");
    assert_eq!(
        ma.last().unwrap()["data"]["external"],
        0,
        "R-09 local revert of known landing must have external=0: {ma:?}"
    );

    let view2 = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        view2["changes"][0]["state"], "open",
        "R-11 must reopen even while L3={l3} stays live: {view2}"
    );
}

#[test]
fn r07_encoding_iso_and_utf16_independent_of_git_log_output_encoding() {
    for enc in ["ISO-8859-1", "UTF-16"] {
        let (repo, store, c0) = init_store(&format!("r07-{enc}"));
        repo.git(&["config", "i18n.logOutputEncoding", enc]);
        let ch = "44444444444444444444444444444444";
        let v1 = make_version(&store, &repo, &c0, ch, "u.txt", "u\n");
        req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
        let t_v1 = repo.git(&["rev-parse", &format!("{v1}^{{tree}}")]);
        let msg = format!(
            "café land\n\nAigit-Change: {ch}\nAigit-Version: {v1}\nAigit-Machine: m1 café-host\nAigit-Agent: bot/café-1\n"
        );
        let l1 = Command::new("git")
            .current_dir(repo.dir())
            .env("GIT_AUTHOR_NAME", "René")
            .env("GIT_AUTHOR_EMAIL", "r@e.invalid")
            .env("GIT_COMMITTER_NAME", "René")
            .env("GIT_COMMITTER_EMAIL", "r@e.invalid")
            .args(["commit-tree", &t_v1, "-p", &c0, "-m", &msg])
            .output()
            .unwrap();
        assert!(l1.status.success());
        let l1 = String::from_utf8(l1.stdout).unwrap().trim().to_string();

        // Non-shared advance must reject with `landing_outside` WITHOUT moving main!
        let store_nolib =
            Store::open_with(aigit_core::Git::new(repo.dir().join(".git")).only_git()).unwrap();
        let e = req_err(&store_nolib, json!({"op": "advance", "commit": l1}));
        assert_eq!(e.code, "landing_outside", "{enc}: {e:?}");
        assert_eq!(
            store_nolib.git.ref_commit(MAIN).unwrap().as_deref(),
            Some(c0.as_str())
        );

        // Shared advance must preserve UTF-8 author/machine/agent without U+FFFD!
        let adv = req(
            &store_nolib,
            json!({"op": "advance", "commit": l1, "shared": true}),
        );
        assert_eq!(adv["advanced"], true, "{enc}: {adv}");
        let ch_view = req(
            &store_nolib,
            json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
        );
        let who = &ch_view["changes"][0]["landings"][0]["who"];
        assert_eq!(who["name"], "René", "{enc}: {who}");
        assert_eq!(who["machine"], "café-host", "{enc}: {who}");
        assert_eq!(who["agent"], "bot/café-1", "{enc}: {who}");
    }
}

#[test]
fn r08_rebuild_when_last_main_equals_main_refreshes_stale_conflicts() {
    let (repo, store, c0) = init_store("r08-stale");
    let ch1 = "55555555555555555555555555555555";
    let ch2 = "66666666666666666666666666666666";
    let v1 = make_version(&store, &repo, &c0, ch1, "shared.txt", "line1-a\n");
    let v2 = make_version(&store, &repo, &c0, ch2, "shared.txt", "line1-b\n");
    req(
        &store,
        json!({"op": "publish", "change": ch1, "commit": v1}),
    );
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch1, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    req(
        &store,
        json!({"op": "close", "change": ch1, "reason": "landed"}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch2, "commit": v2}),
    );

    // Side-branch revert of L1 on main, simulating old binary that moved `last_main` without updating `trunk_landings`.
    let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
    let r1 = commit_tree_parents(&repo, &t0, &[&l1], &format!("rev\n\nAigit-Revert: {l1}\n"));
    repo.git(&["update-ref", MAIN, &r1]);
    {
        let db = Connection::open(store.dir.join("state.db")).unwrap();
        db.execute("UPDATE meta SET value=?1 WHERE key='last_main'", [&r1])
            .unwrap();
        db.execute("DELETE FROM meta WHERE key='trunk_main'", [])
            .unwrap();
    }
    store.done();
    // Opening read triggers `old == main` FullRebuild -> reopens ch1 AND must refresh conflicts with ch2!
    let view = req(
        &store,
        json!({"op": "changes", "ids": [ch1, ch2], "with": ["conflicts"]}),
    );
    assert_eq!(view["changes"][0]["state"], "open", "{view}");
    assert!(
        view["changes"][0]["conflict_count"].as_i64().unwrap() > 0,
        "R-08 stale conflicts were not refreshed on old==main rebuild: {view}"
    );
}

#[test]
fn one_observation_reports_landing_then_revert_across_two_first_parents() {
    let (repo, store, base) = init_store("two-steps-one-observation");
    let change = "1234abcd";
    let version = make_version(&store, &repo, &base, change, "v", "one");
    req(
        &store,
        json!({"op":"publish","change":change,"commit":version}),
    );
    let landing = commit_file(
        &repo,
        &base,
        "v",
        "one",
        &format!("land\n\nAigit-Change: {change}\nAigit-Version: {version}"),
    );
    let revert = commit_file(
        &repo,
        &landing,
        "v",
        "",
        &format!("undo\n\nAigit-Revert: {landing}"),
    );
    repo.git(&["update-ref", MAIN, &revert]);
    let history: Vec<_> = all_events(&store)
        .into_iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .collect();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["kind"], "landed");
    assert_eq!(history[0]["data"]["main"], landing);
    assert_eq!(history[1]["kind"], "reverted");
    assert_eq!(history[1]["data"]["landing"], landing);
    assert_eq!(history[1]["data"]["main"], revert);
}
