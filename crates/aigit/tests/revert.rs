//! Taking one landing back out of main (docs/design.md, "撤回一次落地").
mod common;

use common::{Lab, MAIN};
use serde_json::{Value, json};

/// Change line `n` in a new directory and land it; returns the change.
fn land(lab: &Lab, name: &str, n: usize, text: &str) -> String {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", n, text);
    let change = {
        lab.ok(&w, &["publish"]);
        lab.change(&w)
    };
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    change
}

fn show(lab: &Lab, change: &str) -> Value {
    lab.ok(&lab.repo(), &["show", change])
}

fn revert(lab: &Lab, req: Value) -> Value {
    let mut req = req;
    req["op"] = json!("revert");
    let r = lab.request(req);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    r.json
}

fn run(lab: &Lab) {
    lab.ok(&lab.repo(), &["queue", "run"]);
}

#[test]
fn a_landing_is_taken_back_and_the_change_opens_again() {
    let lab = Lab::new("revert");
    let c1 = land(&lab, "w1", 2, "two");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();

    let entry = revert(&lab, json!({"change": c1}));
    assert_eq!(entry["reverts"], landing.as_str());
    assert_eq!(entry["state"], "queued");
    run(&lab);

    assert_eq!(lab.main_line("f.txt", 2), "2", "the landing is undone");
    assert_eq!(
        lab.commits_on_main(),
        3,
        "by a new commit: main keeps its history"
    );
    let shown = show(&lab, &c1);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    assert_eq!(shown["landed"][0]["reverted"], lab.main());
    assert_eq!(
        lab.entry(entry["entry"].as_i64().unwrap())["state"],
        "landed"
    );
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
    let said = lab
        .events()
        .into_iter()
        .find(|e| e["kind"] == "reverted")
        .unwrap();
    assert_eq!(said["data"]["landing"], landing.as_str());
    assert_eq!(said["data"]["reopened"], true);

    // The change is open with what it had: landing its version again brings it back.
    let version = shown["landed"][0]["version"].as_str().unwrap().to_string();
    let r = lab.request(json!({"op": "enqueue", "change": c1, "version": version}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    run(&lab);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    let shown = show(&lab, &c1);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 2, "{shown}");
    assert!(shown["landed"][1]["reverted"].is_null());
}

#[test]
fn taking_back_a_landing_keeps_what_landed_after_it() {
    let lab = Lab::new("revert-keep");
    let c1 = land(&lab, "w1", 2, "two");
    let _c2 = land(&lab, "w2", 8, "eight");
    revert(&lab, json!({"change": c1}));
    run(&lab);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

#[test]
fn a_landing_that_later_work_built_on_is_not_taken_back_by_force() {
    let lab = Lab::new("revert-built-on");
    let c1 = land(&lab, "w1", 2, "two");
    land(&lab, "w2", 2, "two, and more");
    let before = lab.main();
    let entry = revert(&lab, json!({"change": c1}));
    run(&lab);
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "rejected", "{done}");
    assert_eq!(done["reason"], "conflict");
    assert_eq!(done["detail"]["paths"], json!(["f.txt"]));
    assert_eq!(lab.main(), before, "main is left as it was");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
}

#[test]
fn a_landing_is_taken_back_once() {
    let lab = Lab::new("revert-once");
    let c1 = land(&lab, "w1", 2, "two");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();
    let a = revert(&lab, json!({"landing": landing}));
    let b = revert(&lab, json!({"change": c1}));
    assert_eq!(a["entry"], b["entry"], "asking twice is one request");
    run(&lab);
    assert_eq!(lab.commits_on_main(), 3);

    let again = lab.request(json!({"op": "revert", "landing": landing}));
    assert_ne!(again.code, 0);
    assert_eq!(again.json["error"], "reverted", "{}", again.out);
    // With nothing of the change left in effect, there is nothing to name.
    let none = lab.request(json!({"op": "revert", "change": c1}));
    assert_eq!(none.json["error"], "not_found", "{}", none.out);

    // A second commit on main that names the same landing takes nothing more back.
    lab.settle();
    let repo = lab.repo();
    let message = format!("again\n\nAigit-Revert: {landing}");
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", &message]);
    lab.git(&repo, &["update-ref", MAIN, "HEAD"]);
    run(&lab);
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
}

#[test]
fn a_revert_waiting_in_line_is_not_taken_for_a_landing_of_the_change() {
    // The change landed a part and goes on. Asking for the rest to land while
    // the revert of that part waits makes a request of its own.
    let lab = Lab::new("revert-apart");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    lab.set_line(&w, "f.txt", 8, "eight");
    lab.quiet(&w, &["publish"]);
    run(&lab);
    let c1 = lab.change(&w);
    assert_eq!(show(&lab, &c1)["change"]["state"], "open");

    let r = revert(&lab, json!({"change": c1}));
    let l = lab.quiet(&w, &["land", "--no-wait"]);
    assert_ne!(l["entry"]["entry"], r["entry"], "{l}");
    assert!(l["entry"]["reverts"].is_null(), "{l}");
    run(&lab);
    assert_eq!(lab.entry(r["entry"].as_i64().unwrap())["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

#[test]
fn a_revert_waiting_in_line_survives_main_being_put_back() {
    // Main is put back with git to before a later landing. Reading it again
    // finds the first landing anew; the revert of it still waits its turn.
    let lab = Lab::new("revert-reset");
    let c1 = land(&lab, "w1", 2, "two");
    let first = lab.main();
    land(&lab, "w2", 8, "eight");
    let r = revert(&lab, json!({"change": c1}));
    lab.git(&lab.repo(), &["update-ref", MAIN, &first]);
    lab.git(&lab.repo(), &["reset", "-q", "--hard", &first]);
    run(&lab);
    let done = lab.entry(r["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
}

#[test]
fn the_pre_land_hook_is_told_what_is_taken_back() {
    let lab = Lab::new("revert-hook");
    let c1 = land(&lab, "w1", 2, "two");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = lab.root.join("seen.json");
    lab.hook(&format!(
        "cat > '{}'\necho '{{\"decision\":\"deny\",\"reason\":\"not now\"}}'",
        seen.display()
    ));
    let entry = revert(&lab, json!({"change": c1}));
    run(&lab);
    let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(input["reverts"], landing.as_str());
    assert_eq!(input["change"]["id"], c1.as_str());
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "rejected");
    assert_eq!(done["reason"], "hook");
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

#[test]
fn an_interrupted_revert_is_recorded_once() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(&format!("revert-{point}"));
        let c1 = land(&lab, "w1", 2, "two");
        revert(&lab, json!({"change": c1}));
        let crashed = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(crashed.code, 86, "{point}");
        run(&lab);
        assert_eq!(lab.commits_on_main(), 3, "{point}: taken back exactly once");
        assert_eq!(lab.main_line("f.txt", 2), "2");
        assert_eq!(lab.count("reverted", Some(&c1)), 1, "{point}");
        assert_eq!(show(&lab, &c1)["change"]["state"], "open");
    }
}

#[test]
fn the_directory_on_main_follows_the_revert() {
    let lab = Lab::new("revert-follow");
    let c1 = land(&lab, "w1", 2, "two");
    revert(&lab, json!({"change": c1}));
    run(&lab);
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "2");
}
