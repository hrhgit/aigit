//! QueueV3 wanted/candidate/verdict semantics (`docs/core/merge.md`,
//! `docs/plugins/kernel-interface/`, `formal/AigitFormal/QueueV3/`):
//! version-level verdicts, late/obsolete candidate verdicts, out-of-order
//! landing, zero-check immediate landing, verdict withdrawal, and the three
//! `expect` write guards (`enqueue to`, `advance`, `cancel`).
mod common;

use common::{Lab, MAIN, queued};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).unwrap()
}

fn verdict_count(lab: &Lab, commit: &str) -> i64 {
    db(lab)
        .query_row(
            "SELECT COUNT(*) FROM verdicts WHERE commit_sha=?1",
            [commit],
            |r| r.get(0),
        )
        .unwrap()
}

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

// 187. 对版本说的放行在主干动了以后还算数，不重问该检查；对版本说的不放行在主干没动、
//      没改口时再次 enqueue 返回原退回条目；撤掉结论后再次 enqueue 新开条目并落地；
//      对候选说的不放行再次 enqueue 总是新开条目。
#[test]
fn version_verdicts_survive_main_advance_and_deduplicate_fail() {
    let lab = quiet_lab("verdict-version");
    let repo = lab.repo();

    let c1_log = lab.root.join("c1.log");
    let c2_gate = lab.root.join("c2.ok");
    lab.plugin(
        "vercheck",
        &format!(
            "cat > /dev/null\necho x >> '{}'\necho '{{\"decision\":\"allow\",\"about\":\"version\"}}'\n",
            c1_log.display()
        ),
    );
    lab.plugin(
        "candcheck",
        &format!(
            "cat > /dev/null\nif [ -f '{}' ]; then echo '{{\"decision\":\"allow\"}}'; else echo '{{\"decision\":\"pending\",\"reason\":\"wait\"}}'; fi\n",
            c2_gate.display()
        ),
    );
    lab.name_plugin("aigit.preLand", "vercheck");
    lab.name_plugin("aigit.preLand", "candcheck");

    let (w1, change1, e1) = queued(&lab, "w1", 2, "from-w1");
    let id1 = e1["entry"].as_i64().unwrap();
    let v1 = e1["version"].as_str().unwrap().to_string();
    let cand1 = e1["candidate"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "waiting");
    assert_eq!(fs::read_to_string(&c1_log).unwrap().lines().count(), 1);

    // Move main externally (unrelated commit) -> candidate #1 rebuilt, attempts becomes 2.
    let m0 = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let ext = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext"]);
    let adv = lab.request(json!({"op": "advance", "commit": ext}));
    assert_eq!(adv.code, 0, "{}", adv.out);

    let after_move = lab.entry(id1);
    assert_eq!(after_move["state"], "queued", "{after_move}");
    assert_eq!(after_move["attempts"], 2, "{after_move}");
    assert_ne!(after_move["candidate"].as_str(), Some(cand1.as_str()));
    assert_eq!(
        verdict_count(&lab, &cand1),
        0,
        "superseded candidate verdicts must be deleted"
    );

    // Now let candcheck pass and run queue: vercheck MUST NOT be asked a second time!
    fs::write(&c2_gate, "").unwrap();
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "landed");
    assert_eq!(
        fs::read_to_string(&c1_log).unwrap().lines().count(),
        1,
        "version-level pass survives main advance without re-asking"
    );
    assert_eq!(lab.main_line("f.txt", 2), "from-w1");
    let _ = (w1, change1, v1);

    // Part B: version-level `fail` deduplicates re-enqueue at same main until withdrawn;
    // candidate-level `fail` opens a new entry on re-enqueue.
    let lab2 = quiet_lab("verdict-version-fail");
    lab2.git(&lab2.repo(), &["config", "aigit.preLand", "gate"]);
    let (w, ch, first) = queued(&lab2, "w1", 2, "v1");
    let id_a = first["entry"].as_i64().unwrap();
    let ver = first["version"].as_str().unwrap().to_string();
    let cand_a = first["candidate"].as_str().unwrap().to_string();

    // Candidate-level fail -> rejects id_a, deletes candidate verdict, re-enqueue opens id_b.
    let vf = lab2.request(json!({
        "op": "verdict", "by": "gate", "commit": cand_a, "decision": "fail", "message": "cand bad"
    }));
    assert_eq!(vf.code, 0, "{}", vf.out);
    assert_eq!(vf.json["used"], true);
    assert_eq!(lab2.entry(id_a)["state"], "rejected");
    assert_eq!(verdict_count(&lab2, &cand_a), 0);

    let re1 = lab2.request(json!({"op": "enqueue", "change": ch, "version": ver}));
    let id_b = re1.json["entry"].as_i64().unwrap();
    assert_ne!(id_b, id_a, "candidate fail must open a fresh entry");
    assert_eq!(re1.json["state"], "queued");

    // Version-level fail -> rejects id_b; re-enqueue at same main returns id_b!
    let vf2 = lab2.request(json!({
        "op": "verdict", "by": "gate", "commit": ver, "decision": "fail", "message": "ver bad"
    }));
    assert_eq!(vf2.code, 0, "{}", vf2.out);
    assert_eq!(vf2.json["used"], true);
    assert_eq!(lab2.entry(id_b)["state"], "rejected");
    assert_eq!(verdict_count(&lab2, &ver), 1, "version verdict stays");

    let re2 = lab2.request(json!({"op": "enqueue", "change": ch, "version": ver}));
    assert_eq!(
        re2.json["entry"].as_i64(),
        Some(id_b),
        "version-level fail at same main deduplicates to existing rejected entry: {}",
        re2.out
    );
    assert_eq!(re2.json["state"], "rejected");

    // Withdraw the version-level fail -> re-enqueue opens a new entry id_c.
    let wd = lab2.request(json!({
        "op": "verdict", "by": "gate", "commit": ver, "decision": null
    }));
    assert_eq!(wd.code, 0, "{}", wd.out);
    assert_eq!(verdict_count(&lab2, &ver), 0);
    let re3 = lab2.request(json!({"op": "enqueue", "change": ch, "version": ver}));
    let id_c = re3.json["entry"].as_i64().unwrap();
    assert_ne!(id_c, id_b);
    assert_eq!(re3.json["state"], "queued");
    let _ = w;
}

// 188. 晚到的旧候选结论和不存在的提交结论不起作用（used: false、不落库）；
//      已落地候选上的结论留着（已经是主干提交）；主干提交上的结论可记录且 used: false。
#[test]
fn late_old_candidate_and_unknown_verdicts_are_ignored_while_landed_kept() {
    let lab = quiet_lab("verdict-late");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.preLand", "gate"]);

    let (_w, _ch, e1) = queued(&lab, "w1", 2, "two");
    let id = e1["entry"].as_i64().unwrap();
    let old_cand = e1["candidate"].as_str().unwrap().to_string();

    // Advance main externally so candidate is rebuilt to new_cand.
    let m0 = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let ext = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext"]);
    assert_eq!(lab.request(json!({"op": "advance", "commit": ext})).code, 0);
    let new_cand = lab.entry(id)["candidate"].as_str().unwrap().to_string();
    assert_ne!(new_cand, old_cand);

    // Late verdict on superseded old_cand: accepted with used=false, not stored, no landing.
    let late = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": old_cand, "decision": "pass"
    }));
    assert_eq!(late.code, 0, "{}", late.out);
    assert_eq!(late.json["used"], false, "{}", late.out);
    assert_eq!(verdict_count(&lab, &old_cand), 0);
    assert_eq!(lab.entry(id)["state"], "queued");

    // Verdict on nonexistent commit: used=false, not stored.
    let bogus = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    let ghost = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": bogus, "decision": "pass"
    }));
    assert_eq!(ghost.code, 0, "{}", ghost.out);
    assert_eq!(ghost.json["used"], false, "{}", ghost.out);
    assert_eq!(verdict_count(&lab, bogus), 0);

    // Verdict on current candidate: used=true, lands entry, and verdict stays on main commit.
    let good = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": new_cand, "decision": "pass"
    }));
    assert_eq!(good.code, 0, "{}", good.out);
    assert_eq!(good.json["used"], true, "{}", good.out);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.main(), new_cand);
    assert_eq!(
        verdict_count(&lab, &new_cand),
        1,
        "landed candidate's verdict stays because it is now a main commit"
    );

    // Post-land verdict on a main commit: stored (`verdicts`), returns `used: false`.
    let post = lab.request(json!({
        "op": "verdict", "by": "post-tests", "commit": new_cand, "decision": "pass"
    }));
    assert_eq!(post.code, 0, "{}", post.out);
    assert_eq!(post.json["used"], false, "{}", post.out);
    assert_eq!(verdict_count(&lab, &new_cand), 2);
}

// 189. 后排的先收齐结论先落地，前面的留着并在新主干上重做候选。
#[test]
fn behind_entry_lands_ahead_of_front_entry() {
    let lab = quiet_lab("behind-first");
    lab.git(&lab.repo(), &["config", "aigit.preLand", "gate"]);

    let (_w1, _, e1) = queued(&lab, "w1", 2, "two");
    let (_w2, _, e2) = queued(&lab, "w2", 8, "eight");
    let id1 = e1["entry"].as_i64().unwrap();
    let id2 = e2["entry"].as_i64().unwrap();
    let cand1 = e1["candidate"].as_str().unwrap().to_string();
    let cand2 = e2["candidate"].as_str().unwrap().to_string();

    // Approve entry #2 (behind) while entry #1 (front) has no verdict yet.
    let v = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": cand2, "decision": "pass"
    }));
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(v.json["used"], true);

    assert_eq!(lab.entry(id2)["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
    assert_eq!(lab.main_line("f.txt", 2), "2");

    let e1_now = lab.entry(id1);
    assert_eq!(e1_now["state"], "queued", "{e1_now}");
    assert_eq!(e1_now["attempts"], 2, "candidate rebuilt on new main");
    let cand1_new = e1_now["candidate"].as_str().unwrap().to_string();
    assert_ne!(cand1_new, cand1);

    // Approving entry #1's new candidate lands it too.
    let v1 = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": cand1_new, "decision": "pass"
    }));
    assert_eq!(v1.code, 0, "{}", v1.out);
    assert_eq!(lab.entry(id1)["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

// 190. 不要检查时，land / revert / rollback 的 enqueue 回答里就已经是 landed，主干已更新。
#[test]
fn enqueue_without_checks_lands_immediately_for_land_revert_and_rollback() {
    let lab = quiet_lab("no-checks-immediate");
    let start = lab.main();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let v1 = lab.quiet(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch = lab.change(&w);

    let r_land = lab.request(json!({"op": "enqueue", "change": ch, "version": v1}));
    assert_eq!(r_land.code, 0, "{}", r_land.out);
    assert_eq!(r_land.json["state"], "landed", "{}", r_land.out);
    let landed_sha = lab.main();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(r_land.json["candidate"], landed_sha);

    let r_rev = lab.request(json!({"op": "enqueue", "revert": landed_sha}));
    assert_eq!(r_rev.code, 0, "{}", r_rev.out);
    assert_eq!(r_rev.json["state"], "landed", "{}", r_rev.out);
    assert_eq!(lab.main_line("f.txt", 2), "2");

    // Land again, then rollback immediately on enqueue.
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 8, "eight");
    let v2 = lab.quiet(&w2, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch2 = lab.change(&w2);
    assert_eq!(
        lab.request(json!({"op": "enqueue", "change": ch2, "version": v2}))
            .json["state"],
        "landed"
    );
    let cur = lab.main();
    let r_rb = lab.request(json!({
        "op": "enqueue", "to": start, "expect": {"main": cur}
    }));
    assert_eq!(r_rb.code, 0, "{}", r_rb.out);
    assert_eq!(r_rb.json["state"], "landed", "{}", r_rb.out);
    assert_eq!(lab.main_line("f.txt", 8), "8");
}

// 191. `verdict` 带 `decision: null` 撤掉自己说过的话，不影响别的检查。
#[test]
fn verdict_withdrawal_clears_only_own_check_and_unblocks_state() {
    let lab = quiet_lab("verdict-withdraw");
    let repo = lab.repo();
    lab.git(&repo, &["config", "--add", "aigit.preLand", "c1"]);
    lab.git(&repo, &["config", "--add", "aigit.preLand", "c2"]);

    let (_w, _, e1) = queued(&lab, "w1", 2, "two");
    let id = e1["entry"].as_i64().unwrap();
    let cand = e1["candidate"].as_str().unwrap().to_string();

    assert_eq!(
        lab.request(json!({"op": "verdict", "by": "c1", "commit": cand, "decision": "pass"}))
            .json["used"],
        true
    );
    assert_eq!(
        lab.request(json!({
            "op": "verdict", "by": "c2", "commit": cand, "decision": "pending", "message": "hold"
        }))
        .json["used"],
        true
    );
    let waiting = lab.request(json!({"op": "queue", "entry": id})).json["entries"][0].clone();
    assert_eq!(waiting["state"], "waiting", "{waiting}");

    // Withdraw c2's pending verdict -> state back to queued, c1 still pass, c2 now null.
    let w = lab.request(json!({
        "op": "verdict", "by": "c2", "commit": cand, "decision": null
    }));
    assert_eq!(w.code, 0, "{}", w.out);
    assert_eq!(w.json["used"], true, "{}", w.out);
    assert!(w.json["decision"].is_null(), "{}", w.out);

    let after = lab.request(json!({"op": "queue", "entry": id})).json["entries"][0].clone();
    assert_eq!(after["state"], "queued", "{after}");
    let checks: Vec<(&str, Option<&str>)> = after["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["by"].as_str().unwrap(), c["decision"].as_str()))
        .collect();
    assert_eq!(checks, vec![("c1", Some("pass")), ("c2", None)]);

    // Now c2 says pass -> lands immediately because c1's pass was preserved.
    assert_eq!(
        lab.request(json!({"op": "verdict", "by": "c2", "commit": cand, "decision": "pass"}))
            .code,
        0
    );
    assert_eq!(lab.entry(id)["state"], "landed");
}

// 192. `expect` 的三处：`enqueue to`（expect.main 必填）、`advance`（expect.main 祖先检查）、
//      `cancel`（expect.version）；不存在的提交都算对不上报 `changed`，不报 `not_found`。
#[test]
fn expect_guards_on_rollback_advance_and_cancel() {
    let lab = quiet_lab("expect-three");
    let repo = lab.repo();
    let start = lab.main();
    let bogus = "0123456789abcdef0123456789abcdef01234567";

    // Land one change so start != cur_main.
    let (_w0, _, _) = queued(&lab, "w0", 2, "two");
    let cur_main = lab.main();
    assert_ne!(cur_main, start);

    // (a) `enqueue to`: missing expect.main -> usage; stale or nonexistent -> changed.
    let no_exp = lab.request(json!({"op": "enqueue", "to": start}));
    assert_eq!(no_exp.json["error"], "usage", "{}", no_exp.out);
    let stale_rb = lab.request(json!({
        "op": "enqueue", "to": start, "expect": {"main": start}
    }));
    assert_eq!(stale_rb.json["error"], "changed", "{}", stale_rb.out);
    assert_eq!(stale_rb.json["data"]["main"], cur_main);
    let bogus_rb = lab.request(json!({
        "op": "enqueue", "to": start, "expect": {"main": bogus}
    }));
    assert_eq!(bogus_rb.json["error"], "changed", "{}", bogus_rb.out);
    assert_eq!(bogus_rb.json["data"]["main"], cur_main);

    // (b) `advance`: nonexistent expect.main -> changed (not not_found); ancestor -> succeeds.
    let tree = lab.git(&repo, &["rev-parse", &format!("{cur_main}^{{tree}}")]);
    let next_ext = lab.git(&repo, &["commit-tree", &tree, "-p", &cur_main, "-m", "ext"]);
    let bogus_adv = lab.request(json!({
        "op": "advance", "commit": next_ext, "expect": {"main": bogus}
    }));
    assert_eq!(bogus_adv.json["error"], "changed", "{}", bogus_adv.out);
    assert_eq!(bogus_adv.json["data"]["main"], cur_main);
    let ok_adv = lab.request(json!({
        "op": "advance", "commit": next_ext, "expect": {"main": start}
    }));
    assert_eq!(ok_adv.code, 0, "{}", ok_adv.out);
    assert_eq!(lab.main(), next_ext);

    // (c) `cancel` with `expect.version`.
    lab.git(&repo, &["config", "aigit.preLand", "gate"]);
    let (_w1, _, e1) = queued(&lab, "w1", 5, "five");
    let id1 = e1["entry"].as_i64().unwrap();
    let v1 = e1["version"].as_str().unwrap().to_string();

    // Mismatching or nonexistent expect.version -> changed, entry stays active.
    for wrong in [json!(bogus), json!(null)] {
        let bad = lab.request(json!({
            "op": "cancel", "entry": id1, "expect": {"version": wrong}
        }));
        assert_eq!(bad.code, 1, "{}", bad.out);
        assert_eq!(bad.json["error"], "changed", "{}", bad.out);
        assert_eq!(bad.json["data"]["version"], v1, "{}", bad.out);
        assert_eq!(lab.entry(id1)["state"], "queued");
    }

    // Matching expect.version -> cancels!
    let ok_c = lab.request(json!({
        "op": "cancel", "entry": id1, "expect": {"version": v1}
    }));
    assert_eq!(ok_c.code, 0, "{}", ok_c.out);
    assert_eq!(ok_c.json["state"], "canceled");

    // Already-ended entry still checks expect.version (mismatched -> changed; matching -> ok).
    let bad_again = lab.request(json!({
        "op": "cancel", "entry": id1, "expect": {"version": bogus}
    }));
    assert_eq!(bad_again.code, 1, "{}", bad_again.out);
    assert_eq!(bad_again.json["error"], "changed", "{}", bad_again.out);
    assert_eq!(bad_again.json["data"]["version"], v1, "{}", bad_again.out);
    let again_c = lab.request(json!({
        "op": "cancel", "entry": id1, "expect": {"version": v1}
    }));
    assert_eq!(again_c.code, 0, "{}", again_c.out);
    assert_eq!(again_c.json["state"], "canceled");

    // Non-land entry (rollback) expects version: null.
    let cur = lab.main();
    let rb = lab.request(json!({
        "op": "enqueue", "to": start, "expect": {"main": cur}
    }));
    let rb_id = rb.json["entry"].as_i64().unwrap();
    let bad_rb_c = lab.request(json!({
        "op": "cancel", "entry": rb_id, "expect": {"version": v1}
    }));
    assert_eq!(bad_rb_c.json["error"], "changed", "{}", bad_rb_c.out);
    assert!(bad_rb_c.json["data"]["version"].is_null());
    let ok_rb_c = lab.request(json!({
        "op": "cancel", "entry": rb_id, "expect": {"version": null}
    }));
    assert_eq!(ok_rb_c.code, 0, "{}", ok_rb_c.out);
    assert_eq!(ok_rb_c.json["state"], "canceled");
    let _ = MAIN;
}

#[path = "kernel_verdicts/rules.rs"]
mod rules;
