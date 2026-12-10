//! `aigit revert --to`: main put back to a commit by one commit of its own
//! (docs/core/merge.md, "退回到某个提交";
//! docs/core/acceptance.md #140-#142, #144).
use crate::common::Lab;
use serde_json::{Value, json};

/// Land line `n` from a new directory and wait for it; returns the change.
fn land(lab: &Lab, name: &str, n: usize, text: &str) -> String {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", n, text);
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    r["entry"]["change"].as_str().unwrap().to_string()
}

/// Ask without waiting and with no runner started: the test runs the queue.
fn ask_to(lab: &Lab, to: &str) -> i64 {
    let r = lab.quiet(&lab.repo(), &["revert", "--no-wait", "--to", to]);
    r["entry"]["entry"].as_i64().unwrap()
}

fn run(lab: &Lab) {
    lab.settle();
}

fn state(lab: &Lab, change: &str) -> Value {
    lab.quiet(&lab.repo(), &["show", change])["change"]["state"].clone()
}

fn tree(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["rev-parse", &format!("{commit}^{{tree}}")])
}

/// The hook keeps a request that puts main back waiting until `go` is
/// there; everything else it lets through.
fn hold_rollbacks(lab: &Lab) -> std::path::PathBuf {
    let go = lab.root.join("go");
    lab.hook(&format!(
        "if grep -q '\"landings\"' && [ ! -e '{}' ]; then echo '{{\"decision\":\"pending\",\"reason\":\"later\"}}'; fi",
        go.display()
    ));
    go
}

#[test]
fn main_is_put_back_by_one_commit_and_every_landing_is_taken_back() {
    let lab = Lab::new("to-back");
    let start = lab.main();
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    // A commit made with git on the branch main is in that stretch too.
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 5, "five");
    lab.git(&repo, &["commit", "-q", "-am", "by git"]);
    let c2 = land(&lab, "w2", 8, "eight");
    lab.settle();
    let commits = lab.commits_on_main();
    let upto = lab.main();
    let r = lab.ok(&repo, &["revert", "--to", &start]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(r["entry"]["to"], start.as_str());
    assert_eq!(r["main"], lab.main().as_str());
    let body = lab.git(&repo, &["log", "-1", "--format=%B", &lab.main()]);
    assert!(
        body.contains(&format!("Aigit-Rollback: {start}\n")),
        "{body}"
    );
    assert!(
        body.contains(&format!("Aigit-Rollback-Upto: {upto}\n")),
        "{body}"
    );
    assert_eq!(
        lab.commits_on_main(),
        commits + 1,
        "one commit, history kept"
    );
    assert_eq!(
        tree(&lab, &lab.main()),
        tree(&lab, &start),
        "{}",
        lab.on_main("f.txt")
    );
    for c in [&c1, &c2] {
        assert_eq!(lab.count("reverted", Some(c)), 1, "{c}");
        assert_eq!(state(&lab, c), "open", "reopened");
    }
    let said = lab.text(&repo, &["revert", "--to", &start]);
    assert!(said.contains("没有要退的"), "{said}");
}

#[test]
fn a_commit_off_the_first_parent_line_is_refused() {
    let lab = Lab::new("to-off");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    lab.settle();
    let repo = lab.repo();
    let main = lab.main();
    let t = tree(&lab, &main);
    let aside = lab.git(&repo, &["commit-tree", &t, "-p", &start, "-m", "aside"]);
    let r = lab.run(&repo, &["revert", "--to", &aside], &[], None);
    assert_ne!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["error"], "not_on_main", "{}", r.out);
    // On a merge's second-parent side is not on the line either.
    let merged = lab.git(
        &repo,
        &["commit-tree", &t, "-p", &main, "-p", &aside, "-m", "m"],
    );
    lab.git(&repo, &["merge", "-q", "--ff-only", &merged]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.main(), merged);
    let r = lab.run(&repo, &["revert", "--to", &aside], &[], None);
    assert_eq!(r.json["error"], "not_on_main", "{}", r.out);
    let r = lab.run(&repo, &["revert", "--to", &merged], &[], None);
    assert_eq!(r.json["error"], "empty", "{}", r.out);
    assert!(
        lab.entries().iter().all(|e| e["to"].is_null()),
        "nothing queued"
    );
}

#[test]
fn what_lands_after_the_request_stays() {
    let lab = Lab::new("to-later");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    lab.settle();
    let go = hold_rollbacks(&lab);
    let id = ask_to(&lab, &start);
    run(&lab);
    assert_eq!(lab.entry(id)["state"], "waiting");
    // Another lands after the request, before it is done.
    land(&lab, "w2", 8, "eight");
    lab.settle();
    std::fs::write(&go, "").unwrap();
    lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    run(&lab);
    assert_eq!(lab.entry(id)["state"], "landed", "{}", lab.entry(id));
    assert_eq!(lab.main_line("f.txt", 2), "2", "put back");
    assert_eq!(lab.main_line("f.txt", 8), "eight", "the later one stays");
}

#[test]
fn a_later_landing_on_the_same_lines_turns_the_whole_request_back() {
    let lab = Lab::new("to-conflict");
    let start = lab.main();
    let c1 = land(&lab, "w1", 2, "two");
    let c2 = land(&lab, "w2", 8, "eight");
    lab.settle();
    hold_rollbacks(&lab);
    let id = ask_to(&lab, &start);
    run(&lab);
    let w3 = lab.connect("w3");
    lab.set_line(&w3, "f.txt", 2, "two, and more");
    assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let before = lab.main();
    lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    run(&lab);
    let done = lab.entry(id);
    assert_eq!(done["state"], "rejected", "{done}");
    assert_eq!(done["reason"], "conflict");
    assert_eq!(done["detail"]["paths"], json!(["f.txt"]));
    assert_eq!(lab.main(), before, "main is left as it was");
    assert_eq!(lab.main_line("f.txt", 8), "eight", "not even a part of it");
    for c in [&c1, &c2] {
        assert_eq!(lab.count("reverted", Some(c)), 0);
    }
}

#[test]
fn an_interrupted_rollback_is_done_once() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(&format!("to-{point}"));
        let start = lab.main();
        let c1 = land(&lab, "w1", 2, "two");
        let c2 = land(&lab, "w2", 8, "eight");
        lab.settle();
        let commits = lab.commits_on_main();
        let id = ask_to(&lab, &start);
        let crashed = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point), ("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(crashed.code, 86, "{point}");
        run(&lab);
        assert_eq!(lab.entry(id)["state"], "landed", "{point}");
        assert_eq!(lab.commits_on_main(), commits + 1, "{point}: once");
        assert_eq!(tree(&lab, &lab.main()), tree(&lab, &start), "{point}");
        for c in [&c1, &c2] {
            assert_eq!(lab.count("reverted", Some(c)), 1, "{point}: told once");
        }
    }
}

#[test]
fn one_landing_is_taken_back_by_its_commit_or_its_change() {
    let lab = Lab::new("to-one");
    let c1 = land(&lab, "w1", 2, "two");
    let c2 = land(&lab, "w2", 8, "eight");
    lab.settle();
    let repo = lab.repo();
    let r = lab.ok(&repo, &["revert", &c1[..8]]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    let shown = lab.quiet(&repo, &["show", &c2]);
    let landing = shown["landed"][0]["main"].as_str().unwrap().to_string();
    let said = lab.text(&repo, &["revert", &landing]);
    assert!(said.contains("已撤回落地"), "{said}");
    assert_eq!(lab.main_line("f.txt", 8), "8");
}

// revert --to 退回主干不属于某个改动：排队记录与 cancel/retry 事件的 change 都是 null，不漏出 ""。
#[test]
fn cancel_and_retry_on_rollback_emit_null_change_never_empty_string() {
    let lab = Lab::new("to-null-change");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    lab.settle();
    let go = hold_rollbacks(&lab);

    let id = ask_to(&lab, &start);
    let queued_entry = lab.request(json!({"op": "entry", "entry": id})).json;
    assert!(
        queued_entry["change"].is_null(),
        "rollback entry.change must be null: {queued_entry}"
    );

    run(&lab);
    let waiting = lab.request(json!({"op": "entry", "entry": id})).json;
    assert_eq!(waiting["state"], "waiting", "{waiting}");

    let retried = lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    assert!(retried["change"].is_null(), "{retried}");
    let canceled = lab.quiet(&lab.repo(), &["queue", "cancel", &id.to_string()]);
    assert_eq!(canceled["state"], "canceled", "{canceled}");
    assert!(canceled["change"].is_null(), "{canceled}");

    let evs = lab.events();
    let retry_ev = evs
        .iter()
        .find(|e| e["kind"] == "enqueued" && e["data"]["entry"] == id && e["data"]["retry"] == true)
        .expect("retry enqueued event");
    assert!(retry_ev["change"].is_null(), "{retry_ev}");
    assert!(
        retry_ev["data"].get("who").is_none(),
        "must not inject bogus null who for empty change: {retry_ev}"
    );

    let cancel_ev = evs
        .iter()
        .find(|e| e["kind"] == "canceled" && e["data"]["entry"] == id)
        .expect("cancel event");
    assert!(cancel_ev["change"].is_null(), "{cancel_ev}");
    assert!(cancel_ev["data"].get("who").is_none(), "{cancel_ev}");

    drop(go);
}

// 请求时记下的主干（`upto`）在处理时已经不在主干上了（有人用 git 把主干退到了
// 中间）：不拿它当基础去反并，和要退到的提交不在主干上一样退回（missing）。
#[test]
fn a_rollback_whose_upto_is_gone_from_main_is_rejected() {
    let lab = Lab::new("to-upto-gone");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    lab.settle();
    let middle = lab.main();
    land(&lab, "w2", 8, "eight");
    lab.settle();
    let id = ask_to(&lab, &start);
    lab.git(&lab.repo(), &["update-ref", crate::common::MAIN, &middle]);
    run(&lab);
    let e = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == id)
        .cloned()
        .unwrap();
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["reason"], "missing", "{e}");
    assert_eq!(lab.main(), middle, "main stays where it was put");
}

fn commit_on(lab: &Lab, parent: &str, tree_from: &str, msg: &str) -> String {
    let t = tree(lab, tree_from);
    lab.git(&lab.repo(), &["commit-tree", &t, "-p", parent, "-m", msg])
}

fn advance_landings(lab: &Lab, commit: &str) {
    lab.git(&lab.repo(), &["update-ref", crate::common::MAIN, commit]);
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(lab.main(), commit);
}

#[test]
fn rollback_from_another_center_settles_matching_in_line_entries_by_target_and_upto() {
    let lab = Lab::new("to-other-center");
    let start = lab.main();
    let c1 = land(&lab, "w1", 2, "two");
    let l1 = lab.main();
    let c2 = land(&lab, "w2", 8, "eight");
    let l2 = lab.main();
    let _go = hold_rollbacks(&lab);

    let e1 = ask_to(&lab, &start);
    run(&lab);
    assert_eq!(lab.entry(e1)["state"], "waiting");
    let e2 = ask_to(&lab, &start);
    assert_eq!(lab.entry(e2)["state"], "queued");
    let e3 = ask_to(&lab, &start);
    let canceled = lab.quiet(&lab.repo(), &["queue", "cancel", &e3.to_string()]);
    assert_eq!(canceled["state"], "canceled", "{canceled}");

    // Another center lands a rollback commit with a different SHA and matching (target, upto).
    let msg = format!(
        "from another center\n\nAigit-Rollback: {start}\nAigit-Rollback-Upto: {l2}\nAigit-Revert: {l1}\nAigit-Revert: {l2}\n"
    );
    let other = commit_on(&lab, &l2, &start, &msg);
    assert_ne!(
        lab.entry(e1)["candidate"].as_str(),
        Some(other.as_str()),
        "commit SHA must differ from local candidate"
    );
    advance_landings(&lab, &other);

    assert_eq!(lab.entry(e1)["state"], "landed", "{}", lab.entry(e1));
    assert_eq!(lab.entry(e2)["state"], "landed", "{}", lab.entry(e2));
    assert_eq!(
        lab.entry(e3)["state"],
        "canceled",
        "already-ended entry must stay canceled: {}",
        lab.entry(e3)
    );
    for c in [&c1, &c2] {
        assert_eq!(lab.count("reverted", Some(c)), 1, "{c}");
        assert_eq!(state(&lab, c), "open", "{c}");
    }
}

// kmain2 反例 A（区间含普通 git 提交）：同目标不同 upto 且 Aigit-Revert 集合完全一致时，
// R1(start, L1) 落地绝不能把本机等待的 R2(start, G2) 错认成 landed。
#[test]
fn rollback_counterexample_a_plain_git_commits_different_upto_not_missettled() {
    // 情形 1: start -> L1 -> G2（Aigit-Revert 同为 [L1]）
    let lab = Lab::new("to-ce-a1");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    let l1 = lab.main();
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 5, "five");
    lab.git(&repo, &["commit", "-q", "-am", "plain git g2"]);
    lab.quiet(&repo, &["ls"]);
    let g2 = lab.main();
    assert_ne!(g2, l1);

    let _go = hold_rollbacks(&lab);
    let r2 = ask_to(&lab, &start);
    run(&lab);
    assert_eq!(lab.entry(r2)["state"], "waiting");
    assert_eq!(lab.entry(r2)["to"], start.as_str());
    assert_eq!(lab.entry(r2)["upto"], g2.as_str());

    let msg = format!(
        "rollback r1\n\nAigit-Rollback: {start}\nAigit-Rollback-Upto: {l1}\nAigit-Revert: {l1}\n"
    );
    let rb_r1 = commit_on(&lab, &g2, &g2, &msg);
    advance_landings(&lab, &rb_r1);
    assert_eq!(
        lab.entry(r2)["state"],
        "waiting",
        "R1(start, L1) must not settle R2(start, G2): {}",
        lab.entry(r2)
    );

    // 情形 2: start -> G1 -> G2（纯 git 提交，Aigit-Revert 同为空）
    let lab2 = Lab::new("to-ce-a2");
    let start2 = lab2.main();
    let repo2 = lab2.repo();
    lab2.set_line(&repo2, "f.txt", 2, "g1");
    lab2.git(&repo2, &["commit", "-q", "-am", "plain git g1"]);
    lab2.quiet(&repo2, &["ls"]);
    let g1 = lab2.main();
    lab2.set_line(&repo2, "f.txt", 5, "g2");
    lab2.git(&repo2, &["commit", "-q", "-am", "plain git g2"]);
    lab2.quiet(&repo2, &["ls"]);
    let g2_2 = lab2.main();

    let _go2 = hold_rollbacks(&lab2);
    let r2_2 = ask_to(&lab2, &start2);
    run(&lab2);
    assert_eq!(lab2.entry(r2_2)["state"], "waiting");
    let msg2 = format!("rollback r1\n\nAigit-Rollback: {start2}\nAigit-Rollback-Upto: {g1}\n");
    let rb_r1_2 = commit_on(&lab2, &g2_2, &g2_2, &msg2);
    advance_landings(&lab2, &rb_r1_2);
    assert_eq!(
        lab2.entry(r2_2)["state"],
        "waiting",
        "R1(start, G1) must not settle R2(start, G2): {}",
        lab2.entry(r2_2)
    );
}

// kmain2 反例 B（区间内部分落地已提前撤回）：start -> L1 -> G1 -> L2 -> Rev(L2)，
// R1(start, L1) 与 R2(start, Rev(L2)) 生效落地同为 [L1]，按 (target, upto) 绝不会认错。
#[test]
fn rollback_counterexample_b_pre_reverted_landing_different_upto_not_missettled() {
    let lab = Lab::new("to-ce-b");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    let l1 = lab.main();
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 5, "five");
    lab.git(&repo, &["commit", "-q", "-am", "plain git g1"]);
    lab.quiet(&repo, &["ls"]);
    land(&lab, "w2", 8, "eight");
    let l2 = lab.main();
    let rev = lab.ok(&repo, &["revert", &l2]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    lab.settle();
    let rev_l2 = lab.main();

    let _go = hold_rollbacks(&lab);
    let r2 = ask_to(&lab, &start);
    run(&lab);
    assert_eq!(lab.entry(r2)["state"], "waiting");
    assert_eq!(lab.entry(r2)["upto"], rev_l2.as_str());

    let msg = format!(
        "rollback r1\n\nAigit-Rollback: {start}\nAigit-Rollback-Upto: {l1}\nAigit-Revert: {l1}\n"
    );
    let rb_r1 = commit_on(&lab, &rev_l2, &rev_l2, &msg);
    advance_landings(&lab, &rb_r1);
    assert_eq!(
        lab.entry(r2)["state"],
        "waiting",
        "R1(start, L1) must not settle R2(start, Rev(L2)): {}",
        lab.entry(r2)
    );
}

// 旧格式提交（只有 Aigit-Rollback、没有 Aigit-Rollback-Upto）：
// 外部提交（提交号不同）不按目标乱认；本机候选提交号一致的照旧认成 landed。
#[test]
fn legacy_rollback_commit_without_upto_only_settles_matching_candidate() {
    // 1. 外部旧格式提交（提交号不同）：不认。
    let lab = Lab::new("to-legacy-foreign");
    let start = lab.main();
    land(&lab, "w1", 2, "two");
    let l1 = lab.main();
    let _go = hold_rollbacks(&lab);
    let e1 = ask_to(&lab, &start);
    run(&lab);
    assert_eq!(lab.entry(e1)["state"], "waiting");

    let legacy_msg = format!("legacy rollback\n\nAigit-Rollback: {start}\nAigit-Revert: {l1}\n");
    let foreign = commit_on(&lab, &l1, &start, &legacy_msg);
    advance_landings(&lab, &foreign);
    assert_eq!(
        lab.entry(e1)["state"],
        "waiting",
        "legacy rollback without Aigit-Rollback-Upto must not match foreign commit: {}",
        lab.entry(e1)
    );

    // 2. 本机旧格式提交（候选提交号一致）：经 compat::settle_legacy_rollback 照旧认成 landed。
    let lab2 = Lab::new("to-legacy-own");
    let start2 = lab2.main();
    land(&lab2, "w1", 2, "two");
    let l1_2 = lab2.main();
    let _go2 = hold_rollbacks(&lab2);
    let e2 = ask_to(&lab2, &start2);
    run(&lab2);
    assert_eq!(lab2.entry(e2)["state"], "waiting");

    let own_msg = format!("legacy own\n\nAigit-Rollback: {start2}\nAigit-Revert: {l1_2}\n");
    let own = commit_on(&lab2, &l1_2, &start2, &own_msg);
    rusqlite::Connection::open(lab2.data().join("state.db"))
        .unwrap()
        .execute(
            "UPDATE queue SET candidate=?1, state='landing' WHERE id=?2",
            rusqlite::params![own, e2],
        )
        .unwrap();
    lab2.git(&lab2.repo(), &["update-ref", crate::common::MAIN, &own]);
    lab2.quiet(&lab2.repo(), &["ls"]);
    assert_eq!(
        lab2.entry(e2)["state"],
        "landed",
        "legacy rollback with matching candidate must still settle: {}",
        lab2.entry(e2)
    );
}

#[test]
fn put_back_with_aigit_revert_to_it_does_not_come_back() {
    let lab = Lab::new("to-does-not-come-back");
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    lab.set_line(&w2, "f.txt", 8, "eight");
    lab.quiet(&w2, &["sync"]);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two", "w2 took the landing in");

    let repo = lab.repo();
    let r = lab.ok(&repo, &["revert", "--to", &before]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 2), "2");

    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
    assert_eq!(lab.main_line("f.txt", 2), "2", "taken out of w2 as well");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
}
