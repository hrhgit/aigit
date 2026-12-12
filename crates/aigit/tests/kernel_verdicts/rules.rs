//! The same main, version and checks can yield a different merge. Reading
//! ordinary state first must not consume the queue's chance to notice it.
use super::*;
use serde_json::Value;

fn ask(lab: &Lab, request: Value) -> Value {
    let r = lab.request(request);
    assert_eq!(r.code, 0, "{}", r.out);
    r.json
}

fn rules(lab: &Lab, attrs: &str) {
    fs::write(lab.repo().join(".git/info/attributes"), attrs).unwrap();
    ask(lab, json!({"op":"main"}));
}

fn scenario(name: &str) -> (Lab, Value) {
    let lab = quiet_lab(name);
    lab.no_follow();
    let first = lab.connect("first");
    let next = lab.connect("next");
    let publish = |dir, s| {
        lab.set_line(dir, "f.txt", 2, s);
        let v = lab.quiet(dir, &["publish"])["published"].clone();
        json!({"op":"enqueue", "change":lab.change(dir), "version":v})
    };
    let a = publish(&first, "first");
    let b = publish(&next, "next");
    assert_eq!(ask(&lab, a)["state"], "landed");
    (lab, b)
}

fn vote(lab: &Lab, candidate: &Value, by: &str, decision: Value) -> Value {
    ask(
        lab,
        json!({"op":"verdict","by":by,"commit":candidate,"decision":decision}),
    )
}

#[test]
fn rejected_land_is_rechecked_after_an_ordinary_read_observed_new_rules() {
    let (lab, b) = scenario("recheck-conflict");
    let old = ask(&lab, b.clone());
    assert_eq!(old["reason"], "conflict", "{old}");
    assert_eq!(ask(&lab, b.clone())["entry"], old["entry"]);
    rules(&lab, "f.txt merge=union\n");
    let next = ask(&lab, b);
    assert_eq!(next["state"], "landed", "{next}");
    assert_ne!(next["entry"], old["entry"]);
    assert_eq!(
        lab.entry(old["entry"].as_i64().unwrap())["reason"],
        "conflict"
    );
    let content = lab.git(&lab.repo(), &["show", "refs/aigit/main:f.txt"]);
    assert!(content.contains("first") && content.contains("next"));
}

#[test]
fn a_noop_from_one_driver_does_not_hide_a_new_result() {
    let (lab, b) = scenario("recheck-noop");
    lab.git(
        &lab.repo(),
        &["config", "merge.take-main.driver", "cat %B > %A"],
    );
    rules(&lab, "f.txt merge=take-main\n");
    let empty = ask(&lab, b.clone());
    assert_eq!(empty["state"], "noop", "{empty}");
    assert_eq!(ask(&lab, b.clone())["entry"], empty["entry"]);
    rules(&lab, "f.txt merge=union\n");
    assert_eq!(ask(&lab, b)["state"], "landed");
}

#[test]
fn expired_candidate_votes_cannot_land_or_mask_a_current_conflict() {
    for decision in ["pass", "fail", "pending"] {
        let (lab, b) = scenario("stale-verdict");
        lab.name_plugin("aigit.preLand", "gate");
        rules(&lab, "f.txt merge=union\n");
        let before = lab.main();
        let e = ask(&lab, b);
        let old = &e["candidate"];
        assert!(old.is_string(), "{e}");
        rules(&lab, "");
        let late = vote(&lab, old, "gate", json!(decision));
        assert_eq!(late["used"], false, "{late}");
        assert_eq!(lab.main(), before);
        let now = lab.entry(e["entry"].as_i64().unwrap());
        assert_eq!(now["reason"], "conflict", "{now}");
        assert_eq!(verdict_count(&lab, old.as_str().unwrap()), 0);
    }
}

#[test]
fn only_a_changed_candidate_loses_its_own_verdict() {
    let (lab, b) = scenario("different-result");
    lab.name_plugin("aigit.preLand", "first");
    lab.name_plugin("aigit.preLand", "second");
    rules(&lab, "f.txt merge=union\n");
    let e = ask(&lab, b.clone());
    let id = e["entry"].as_i64().unwrap();
    let old = &e["candidate"];
    let by_version = &b["version"];
    assert_eq!(vote(&lab, old, "first", json!("pass"))["used"], true);
    assert_eq!(
        vote(&lab, by_version, "second", json!("pending"))["used"],
        true
    );
    rules(&lab, "f.txt merge=union\nelsewhere merge=union\n");
    let same = lab.entry(id);
    assert_eq!(same["candidate"], *old);
    assert_eq!(same["attempts"], 1);
    assert_eq!(verdict_count(&lab, old.as_str().unwrap()), 1);
    lab.git(&lab.repo(), &["config", "merge.keep.driver", "true"]);
    rules(&lab, "f.txt merge=keep\n");
    let other = lab.entry(id);
    assert_ne!(other["candidate"], *old, "{other}");
    assert_eq!(other["attempts"], 2);
    assert_eq!(verdict_count(&lab, old.as_str().unwrap()), 0);
    assert_eq!(verdict_count(&lab, by_version.as_str().unwrap()), 1);
    assert_eq!(vote(&lab, old, "first", json!("fail"))["used"], false);
    assert_eq!(
        vote(&lab, by_version, "second", json!("pass"))["used"],
        true
    );
    assert_ne!(lab.entry(id)["state"], "landed");
    assert_eq!(
        vote(&lab, &other["candidate"], "first", json!("pass"))["used"],
        true
    );
    assert_eq!(lab.main_line("f.txt", 2), "next");
}

#[test]
fn changing_the_check_list_does_not_run_a_pass_before_the_vote() {
    for decision in [json!("fail"), Value::Null] {
        let lab = quiet_lab("vote-first");
        lab.name_plugin("aigit.preLand", "a");
        lab.name_plugin("aigit.preLand", "b");
        let (_, _, e) = queued(&lab, "w", 2, "new");
        let before = lab.main();
        assert_eq!(
            vote(&lab, &e["candidate"], "a", json!("pass"))["used"],
            true
        );
        lab.git(&lab.repo(), &["config", "--unset", "aigit.preLand", "^b$"]);
        rules(&lab, "elsewhere merge=union\n");
        let last = vote(&lab, &e["candidate"], "a", decision.clone());
        assert_eq!(last["used"], true);
        let current = lab.entry(e["entry"].as_i64().unwrap());
        assert_eq!(lab.main(), before);
        assert_eq!(
            current["state"],
            if decision.is_null() {
                "queued"
            } else {
                "rejected"
            }
        );
    }
}

#[test]
fn revert_rechecks_its_old_merge_refusal_on_the_same_main() {
    let lab = quiet_lab("recheck-revert");
    let (_, _, land) = queued(&lab, "a", 2, "first");
    assert_eq!(land["state"], "landed");
    let landed = lab.main();
    let (_, _, after) = queued(&lab, "b", 2, "second");
    assert_eq!(after["state"], "landed");
    let undo = json!({"op":"enqueue","revert":landed});
    let blocked = ask(&lab, undo.clone());
    assert_eq!(blocked["reason"], "conflict", "{blocked}");
    assert_eq!(ask(&lab, undo.clone())["entry"], blocked["entry"]);
    rules(&lab, "f.txt merge=union\n");
    let retried = ask(&lab, undo);
    assert_eq!(retried["state"], "landed", "{retried}");
    assert_ne!(blocked["entry"], retried["entry"]);
}

#[test]
fn a_resubmission_does_not_reuse_a_canceled_candidate_even_in_the_same_second() {
    let lab = quiet_lab("late-canceled");
    lab.name_plugin("aigit.preLand", "gate");
    let (_, change, mut e) = queued(&lab, "w", 2, "new");
    let version = e["version"].clone();
    let main = lab.main();
    for _ in 0..3 {
        let old = e["candidate"].clone();
        assert!(old.is_string(), "{e}");
        ask(&lab, json!({"op":"cancel","entry":e["entry"]}));
        e = ask(
            &lab,
            json!({"op":"enqueue","change":change,"version":version}),
        );
        assert_ne!(e["candidate"], old, "{e}");
        assert_eq!(vote(&lab, &old, "gate", json!("pass"))["used"], false);
        assert_eq!(lab.main(), main);
    }
}

#[test]
fn conditional_enqueue_distinguishes_cancellation_replacement_and_no_prior_entry() {
    let lab = quiet_lab("observe-queue");
    lab.name_plugin("aigit.preLand", "gate");
    let dir = lab.connect("w");
    lab.set_line(&dir, "f.txt", 2, "first");
    let first = lab.quiet(&dir, &["publish"])["published"].clone();
    let request = |version: &Value, observed: Value| {
        json!({
            "op":"enqueue", "change":lab.change(&dir), "version":version, "expect":{"queue":observed}
        })
    };
    let view = |e: &Value| json!({"entry":e["entry"],"state":e["state"],"version":e["version"]});
    let one = ask(&lab, request(&first, Value::Null));
    assert_eq!(one["state"], "queued");
    let before = view(&one);
    let stale = lab.request(request(&first, Value::Null));
    assert_eq!(stale.json["error"], "changed");
    assert_eq!(stale.json["data"]["queue"], before);
    lab.set_line(&dir, "f.txt", 2, "second");
    let second = lab.quiet(&dir, &["publish"])["published"].clone();
    let two = ask(&lab, request(&second, before.clone()));
    assert_eq!(one["entry"], two["entry"]);
    assert_ne!(one["version"], two["version"]);
    let stale = lab.request(request(&second, before));
    assert_eq!(stale.json["error"], "changed");
    let cancelled = ask(&lab, json!({"op":"cancel","entry":two["entry"]}));
    let stale = lab.request(request(&second, view(&two)));
    assert_eq!(stale.json["error"], "changed");
    assert_eq!(stale.json["data"]["queue"], view(&cancelled));
    assert_eq!(
        lab.entry(two["entry"].as_i64().unwrap())["state"],
        "canceled"
    );
    let intentional = ask(&lab, request(&second, view(&cancelled)));
    assert_ne!(intentional["entry"], two["entry"]);
    for bad in [
        json!({}),
        json!(false),
        json!({"entry":1,"version":second,"state":"bogus"}),
        json!({"entry":1,"version":second,"state":"queued","x":false}),
    ] {
        assert_eq!(lab.request(request(&second, bad)).json["error"], "usage");
    }
    for req in [
        json!({"op":"enqueue","revert":lab.main(),"expect":{"queue":null}}),
        json!({"op":"enqueue","to":lab.main(),"expect":{"main":lab.main(),"queue":null}}),
        json!({"op":"enqueue","change":lab.change(&dir),"version":second,"expect":{"main":lab.main()}}),
    ] {
        assert_eq!(lab.request(req).json["error"], "usage");
    }
}
