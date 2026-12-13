//! Second-parent shared-trunk landings and revert-during-hold baseline
//! verification (`docs/plan-local/plan.md` final integration + `docs/plan-revert.md`).
use crate::common::{LINES, Lab, landed};
use crate::{
    NR, assert_trunk_and_main_branch_level, commit_file_on, diff_names, enqueue_and_land, head,
    hold, land_and_settle, make_merge_commit, staged, staged_line,
};
use serde_json::{Value, json};
use std::path::Path;

/// Create a simulated remote landing commit on `base` (with `Aigit-Change` and
/// `Aigit-Version` trailers) and publish its version commit into this center.
fn build_remote_landing(
    lab: &Lab,
    base: &str,
    path: &str,
    content: &str,
) -> (String, String, String) {
    let change = "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d".to_string();
    let ver_msg = format!("remote version\n\nAigit-Change: {change}\n");
    let version = commit_file_on(lab, base, path, content, &ver_msg);
    let pub_req = lab.request(json!({
        "op": "publish",
        "change": change,
        "commit": version,
    }));
    assert_eq!(pub_req.code, 0, "{} {}", pub_req.out, pub_req.err);
    let land_msg = format!(
        "remote landing\n\nAigit-Change: {change}\nAigit-Version: {version}\n\
         Aigit-Machine: 11111111111111111111111111111111 remote-box\n"
    );
    let landing = commit_file_on(lab, base, path, content, &land_msg);
    (change, version, landing)
}

fn assert_live_landings(lab: &Lab, ids: &[&str], expected_commits: &[&str]) {
    let view = lab.request(json!({
        "op": "changes",
        "ids": ids,
        "with": ["landings"],
    }));
    assert_eq!(view.code, 0, "{}", view.out);
    for (idx, expected) in expected_commits.iter().enumerate() {
        let item = &view.json["changes"][idx];
        assert_eq!(item["landing_count"], 1, "{}", view.out);
        assert_eq!(
            item["landings"][0]["main_commit"], *expected,
            "{}",
            view.out
        );
        assert!(item["landings"][0]["reverted"].is_null(), "{}", view.out);
    }
}

fn assert_a_reverted_status(st: &Value, expected_missed: &str, expected_landing: &str) {
    assert_eq!(st["missed_landing"], expected_missed, "{st}");
    assert_eq!(st["behind"], true, "{st}");
    assert!(st["status"]["last_landed"].is_null(), "{st}");
    let reverted = st["reverted"].as_array().expect("reverted list");
    assert!(
        reverted.iter().any(|r| r["landing"] == expected_landing),
        "reverted landing {expected_landing} missing from status: {st}"
    );
}

fn verify_a_post_revert_catch_up_and_land(lab: &Lab, a: &Path, ha: &str, m_after: &str) {
    let pc = lab.quiet(a, &["publish", "--release-hold", "h2", "--catch-up"]);
    let va2 = pc["published"]
        .as_str()
        .expect("remaining keep.txt must be published")
        .to_string();
    assert_eq!(pc["base"], m_after, "{pc}");
    assert_eq!(pc["behind"], false, "{pc}");
    assert!(pc["missed_landing"].is_null(), "{pc}");

    // HEAD is an Aigit-Catch-Up merge with H_a on its first-parent line and tree == M_after.
    let head_a = head(lab, a);
    assert_eq!(lab.git(a, &["merge-base", &head_a, m_after]), m_after);
    assert_eq!(
        lab.git_code(a, &["merge-base", "--is-ancestor", ha, &head_a])
            .0,
        0
    );
    assert_eq!(
        lab.git(a, &["rev-parse", &format!("{head_a}^{{tree}}")]),
        lab.git(a, &["rev-parse", &format!("{m_after}^{{tree}}")])
    );

    // Reverted line 2 is gone; remote/peer files arrived; half-staged keep.txt is preserved.
    assert_eq!(lab.line(a, "f.txt", 2), "2");
    assert_eq!(staged_line(lab, a, "f.txt", 2).as_deref(), Some("2"));
    assert_eq!(lab.read(a, "remote.txt"), "from-remote\n");
    assert_eq!(lab.read(a, "c.txt"), "after-revert\n");
    assert_eq!(staged(lab, a, "keep.txt"), "staged-keep");
    assert_eq!(lab.read(a, "keep.txt"), "staged-keep\nworktree-extra\n");
    assert_eq!(lab.status(a), "AM keep.txt");

    // Next published version carries ONLY keep.txt (never re-publishes reverted f.txt).
    assert_eq!(diff_names(lab, a, m_after, &va2), vec!["keep.txt"]);

    // Final landing keeps revert respected and delivers keep.txt onto trunk.
    let final_land = lab.ok(a, &["land"]);
    assert!(landed(&final_land), "{final_land}");
    lab.settle();
    let m_final = lab.main();
    assert_trunk_and_main_branch_level(lab, &m_final);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.on_main("remote.txt"), "from-remote");
    assert_eq!(lab.on_main("c.txt"), "after-revert");
    assert_eq!(lab.on_main("keep.txt"), "staged-keep\nworktree-extra");
}

#[test]
fn second_parent_shared_landing_then_revert_while_held_preserves_commit_and_staged_baseline() {
    let lab = Lab::new("p2-shared-revert");
    let m0 = lab.main();
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));

    // 1. Held A commits H_a and lands L_a locally while held at H_a (base=M0).
    hold(&lab, &a, &["h1", "h2"]);
    lab.set_line(&a, "f.txt", 2, "a-side-l1");
    lab.git(&a, &["add", "f.txt"]);
    lab.git(&a, &["commit", "-qm", "a local side commit"]);
    let ha = head(&lab, &a);
    let (ch_a, _va, la) = enqueue_and_land(&lab, &a);
    assert_eq!(head(&lab, &a), ha);

    // 2. Shared-trunk merge M_shared has p1 = remote landing, p2 = local landing L_a.
    let (ch_rem, _v_rem, l_rem) = build_remote_landing(&lab, &m0, "remote.txt", "from-remote\n");
    let m_shared = make_merge_commit(&lab, &l_rem, &la, "merge local landing via p2");

    // Counterexample: plain `advance` without `shared: true` refuses M_shared.
    let refused = lab.request(json!({"op": "advance", "commit": m_shared}));
    assert_ne!(refused.code, 0, "{}", refused.out);
    assert_eq!(lab.main(), la);

    // `advance(shared: true)` accepts M_shared, keeps both p1 and p2 landings live,
    // aligns `refs/heads/main`, and spreads to unheld C while leaving held A alone.
    let adv = lab.request(json!({"op": "advance", "commit": m_shared, "shared": true}));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);
    assert_eq!(adv.json["advanced"], true, "{}", adv.out);
    lab.settle();
    assert_trunk_and_main_branch_level(&lab, &m_shared);
    assert_live_landings(&lab, &[&ch_rem, &ch_a], &[&l_rem, &la]);
    assert_eq!(lab.count("landed", Some(&ch_a)), 1);
    assert_eq!(head(&lab, &c), m_shared);
    assert_eq!(lab.line(&c, "f.txt", 2), "a-side-l1");
    assert_eq!(lab.read(&c, "remote.txt"), "from-remote\n");
    assert_eq!(head(&lab, &a), ha);
    assert_eq!(
        lab.quiet(&a, &["status", "--no-plugins"])["missed_landing"],
        m_shared
    );

    // 3. B reverts L_a on trunk and C lands c.txt while A stays held with half-staged keep.txt.
    lab.quiet(&b, &["sync"]);
    let rev = lab.ok(&b, &["revert", &la, "-m", "revert side landing"]);
    assert!(landed(&rev), "{rev}");
    lab.settle();
    let ra = lab.main();
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.on_main("remote.txt"), "from-remote");
    assert_eq!(lab.line(&c, "f.txt", 2), "2");

    lab.write(&c, "c.txt", "after-revert\n");
    land_and_settle(&lab, &c);
    let m_after = lab.main();
    assert_ne!(m_after, ra);

    // A creates half-staged `keep.txt` (`AM keep.txt`) while still held.
    lab.write(&a, "keep.txt", "staged-keep\n");
    lab.git(&a, &["add", "keep.txt"]);
    lab.write(&a, "keep.txt", "staged-keep\nworktree-extra\n");

    let st_a = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_a_reverted_status(&st_a, &m_shared, &la);

    // Releasing only `h1` must refuse with `busy` because A has a missed own landing.
    let busy = lab.run(
        &a,
        &["publish", "--release-hold", "h1", "--catch-up"],
        &[NR],
        None,
    );
    assert_eq!(
        (busy.code, busy.json["error"].as_str()),
        (1, Some("busy")),
        "{}",
        busy.out
    );
    assert_eq!(head(&lab, &a), ha);
    assert_eq!(staged(&lab, &a, "keep.txt"), "staged-keep");

    // Releasing the last hold `h2` walks M0 -> M_shared -> M_after without new landings.
    verify_a_post_revert_catch_up_and_land(&lab, &a, &ha, &m_after);
}

#[test]
fn reverted_while_held_with_local_refinement_advances_baseline_and_blocks_relanding() {
    refine_after_revert(false);
}

#[test]
fn refine_after_both_landing_and_revert_entered_from_the_second_parent() {
    refine_after_revert(true);
}

fn refine_after_revert(shared: bool) {
    let lab = Lab::new("revert-held-refine");
    let base = lab.main();
    let (a, b) = (lab.connect("a"), lab.connect("b"));

    hold(&lab, &a, &["h1"]);
    lab.set_line(&a, "f.txt", 2, "a-v1");
    let (_ch_a, _v1, la) = enqueue_and_land(&lab, &a);

    let rev = lab.ok(&b, &["revert", &la, "-m", "drop a-v1"]);
    assert!(landed(&rev), "{rev}");
    lab.settle();
    let mut ra = lab.main();
    if shared {
        let peer = commit_file_on(&lab, &base, "peer.txt", "remote\n", "peer");
        ra = make_merge_commit(&lab, &peer, &ra, "shared");
        let adv = lab.request(json!({"op":"advance", "commit":ra, "shared":true}));
        assert_eq!(adv.code, 0, "{}", adv.err);
        lab.settle();
    }

    // While still held, A refines the exact line that was landed and reverted.
    lab.set_line(&a, "f.txt", 2, "a-refined");

    // Release hold: step 1 advances A to L_a (clearing missed_landing), step 2 hits
    // genuine conflict with R_a, and A publishes `a-refined` on base=L_a (not M0).
    let pc = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    let v_ref = pc["published"].as_str().expect("refined version published");
    assert_eq!(head(&lab, &a), la, "{pc}");
    assert!(pc["missed_landing"].is_null(), "{pc}");
    assert_eq!(pc["behind"], true, "{pc}");
    assert_eq!(pc["catch_up_blocked"], json!(["f.txt"]), "{pc}");
    assert_eq!(pc["catch_up_blocked_conflict"], true, "{pc}");
    assert_eq!(pc["status"]["version"]["commit"], v_ref, "{pc}");
    assert_eq!(pc["status"]["version"]["base"], la, "{pc}");
    assert_eq!(
        pc["status"]["conflicts"][0]["paths"],
        json!(["f.txt"]),
        "{pc}"
    );

    // Blind `land` is rejected for conflict; trunk stays at R_a.
    let rej = lab.run(&a, &["land"], &[], None);
    assert_ne!(rej.code, 0, "{} {}", rej.out, rej.err);
    assert_eq!(lab.main(), ra);
    assert_eq!(lab.main_line("f.txt", 2), "2");

    // Explicit `merge` -> resolve -> `sync` -> `land` succeeds cleanly.
    let m = lab.ok(&a, &["merge"]);
    assert_eq!(m["unresolved"], json!(["f.txt"]), "{m}");
    lab.write(&a, "f.txt", LINES);
    lab.set_line(&a, "f.txt", 2, "a-resolved-after-revert");
    lab.ok(&a, &["sync"]);
    land_and_settle(&lab, &a);
    assert_eq!(lab.main_line("f.txt", 2), "a-resolved-after-revert");
}

/// The first-parent tip does not contain the edit. Its second parent
/// already contains both the landing and the revert of that landing.
#[test]
fn same_step_second_parent_land_and_revert_while_held_must_not_republish_reverted_edit() {
    let lab = Lab::new("repro-same-step-p2-revert");
    let m0 = lab.main();
    let (a, b) = (lab.connect("a"), lab.connect("b"));

    hold(&lab, &a, &["h1"]);
    lab.set_line(&a, "f.txt", 2, "a-yielded");
    let (change, version, la) = enqueue_and_land(&lab, &a);

    // Revert L_a locally BEFORE merging onto shared trunk's first-parent line.
    let rev = lab.ok(&b, &["revert", &la, "-m", "yield before shared merge"]);
    assert!(landed(&rev), "{rev}");
    lab.settle();
    let ra = lab.main();
    assert_eq!(lab.main_line("f.txt", 2), "2");

    // Shared trunk advances to M_shared(p1=P_remote, p2=R_a) while A is still held.
    let p_remote = commit_file_on(&lab, &m0, "remote.txt", "from-remote\n", "remote P1");
    let m_shared = make_merge_commit(&lab, &p_remote, &ra, "merge yielded p2 onto remote");
    let adv = lab.request(json!({"op": "advance", "commit": m_shared, "shared": true}));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);
    lab.settle();
    assert_trunk_and_main_branch_level(&lab, &m_shared);

    // Both commits have the same trunk step. Only L has a live landing.
    let tree = |id: &str| lab.git(&a, &["rev-parse", &format!("{id}^{{tree}}")]);
    for (target, expected) in [
        (&la, tree(&version)),
        (&ra, tree(&m0)),
        (&m_shared, tree(&m0)),
    ] {
        let answer = lab.request(json!({
            "op":"merge", "change":change, "version":version, "base":m0,
            "tree":version, "theirs":target,
        }));
        assert_eq!(answer.code, 0, "{} {}", answer.out, answer.err);
        assert_eq!(
            answer.json["base_tree"], expected,
            "{target}: {}",
            answer.out
        );
    }

    // The directory must see both the revert and the original landing.
    let st_before = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st_before["reverted_total"], 1, "{st_before}");
    assert_eq!(st_before["reverted"][0]["landing"], la, "{st_before}");
    assert_eq!(st_before["reverted"][0]["revert_commit"], ra, "{st_before}");

    // Release A's last hold at turn boundary: per docs/plan-revert.md and
    // docs/plan-local/README.md, the reverted edit must not survive or re-publish.
    let pc = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert_eq!(head(&lab, &a), m_shared, "{pc}");
    assert_eq!(lab.read(&a, "remote.txt"), "from-remote\n");
    assert_eq!(
        lab.line(&a, "f.txt", 2),
        "2",
        "reverted edit must not survive in A's worktree after catching up to M_shared: {pc}"
    );
    assert!(
        pc["published"].is_null(),
        "reverted edit must not be republished on top of M_shared: {pc}"
    );
}
