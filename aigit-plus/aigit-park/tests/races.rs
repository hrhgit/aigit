use crate::common::{AFTER_B, BAD, FIXED, Lab, OLD};
use serde_json::Value;
use std::fs;

pub fn wrapper(lab: &Lab, stage: &str) -> std::path::PathBuf {
    lab.wrapper(&format!("stage='{stage}'\n{}", include_str!("advance.sh")))
}

/// Interpose only on the first advance. Forward it to the real CLI and keep
/// the real result for assertions while the worker retries.
pub fn race(lab: &Lab, run_other_landing: impl FnOnce() -> String) -> Value {
    let wrapper = wrapper(lab, "race");
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| lab.through(&wrapper));
        let gate = lab.root.join("gate");
        lab.wait("worker is about to advance the judged tree", || {
            gate.join("candidate").is_file() || worker.is_finished()
        });
        if worker.is_finished() {
            panic!("worker exited before advance: {:?}", worker.join().unwrap());
        }
        let next = run_other_landing();
        fs::write(gate.join("go"), []).unwrap();
        let result = worker.join().unwrap();
        assert_eq!(result.code, 0, "{result:?}");
        let refused: Value =
            serde_json::from_slice(&fs::read(gate.join("result")).unwrap()).unwrap();
        assert_eq!(refused["error"], "not_fast_forward", "{refused}");
        assert_eq!(
            fs::read_to_string(gate.join("main-after")).unwrap().trim(),
            next
        );
        assert_eq!(result.json["retries"], 1, "{result:?}");
        result.json
    })
}

#[test]
fn stop_recomputes_the_whole_set_after_a_touching_landing() {
    let lab = Lab::new("race-stop-touch");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let first = lab.land(&a, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    let mut second = String::new();
    let parked = race(&lab, || {
        lab.write(&b, "api.txt", AFTER_B);
        lab.write(&b, "side.txt", "whole landing\n");
        let landed = lab.aigit(&b, &["land"]);
        assert_eq!(landed["entry"]["state"], "landed", "{landed}");
        second = lab.main_commit();
        second.clone()
    });
    assert_eq!(
        parked["parked"],
        serde_json::json!([first, second]),
        "{parked}"
    );
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
    assert!(lab.compiled(&lab.main_commit()));
    assert!(lab.hold(&b));
    assert_eq!(lab.count("Aigit-Park"), 1);
}

#[test]
fn stop_rejudges_after_a_new_caller_and_leaves_main_alone() {
    let lab = Lab::new("race-stop-dependency");
    let a = lab.connect("a");
    let c = lab.connect("c");
    lab.land(&a, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    let mut next = String::new();
    let result = race(&lab, || {
        lab.write(&c, "caller.txt", "call=new\n");
        assert_eq!(lab.aigit(&c, &["land"])["entry"]["state"], "landed");
        next = lab.main_commit();
        next.clone()
    });
    assert_eq!(result["problem"]["reason"], "judge", "{result}");
    assert_eq!(lab.main_commit(), next);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&a));
}

#[test]
fn restore_recomputes_after_a_touching_landing() {
    let lab = Lab::new("race-return-touch");
    let a = lab.connect("a");
    let c = lab.connect("c");
    lab.land(&a, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    let stopped = lab.reconcile();
    assert!(stopped["stopped"].is_string(), "{stopped}");
    lab.settle();
    lab.repair(&a);
    let result = race(&lab, || {
        lab.write(&c, "api.txt", &OLD.replace("beta=initial", "beta=late"));
        assert_eq!(lab.aigit(&c, &["land"])["entry"]["state"], "landed");
        lab.main_commit()
    });
    assert!(result["unparked"].is_string(), "{result}");
    assert!(lab.compiled(&lab.main_commit()));
    assert_eq!(
        lab.on_main("api.txt"),
        FIXED.replace("beta=initial", "beta=late").trim_end()
    );
    assert_eq!(lab.count("Aigit-Unpark"), 1);
}

#[test]
fn restore_rejudges_after_a_new_caller_and_stays_parked() {
    let lab = Lab::new("race-return-dependency");
    let a = lab.connect("a");
    let c = lab.connect("c");
    lab.land(&a, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    let stopped = lab.reconcile();
    assert!(stopped["stopped"].is_string(), "{stopped}");
    lab.settle();
    lab.repair(&a);
    let mut next = String::new();
    race(&lab, || {
        lab.write(&c, "late.txt", "call=old\n");
        assert_eq!(lab.aigit(&c, &["land"])["entry"]["state"], "landed");
        next = lab.main_commit();
        next.clone()
    });
    assert_eq!(lab.main_commit(), next);
    let state = lab.status();
    assert_eq!(
        state["parks"][0]["attempt"]["problem"]["data"]["judge"]["new"][0]["path"], "late.txt",
        "{state}"
    );
    assert_eq!(lab.count("Aigit-Unpark"), 0);
    assert!(lab.hold(&a));
}

#[test]
fn recovery_replays_the_same_stop_if_the_original_advance_can_still_finish() {
    let lab = Lab::new("interrupted-advance");
    let a = lab.connect("a");
    lab.land(&a, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    let wrapper = wrapper(&lab, "interrupted");
    let old = lab.through(&wrapper);
    assert_eq!(old.code, -1, "{old:?}");
    let request: Value =
        serde_json::from_slice(&fs::read(lab.root.join("request")).unwrap()).unwrap();
    let finished = lab.reconcile();
    assert!(finished["stopped"].is_string(), "{finished}");
    assert_eq!(lab.main_commit(), request["commit"]);
    assert!(lab.hold(&a) && lab.compiled(&lab.main_commit()));
    fs::write(lab.root.join("go"), []).unwrap();
    lab.wait("late advance returns without a second stop", || {
        fs::read(lab.root.join("response"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|response| response["advanced"] == false)
    });
    assert_eq!(lab.count("Aigit-Park"), 1);
    lab.repair(&a);
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 1);
}

#[test]
fn broken_stream_preserves_unconfirmed_stop_and_checks_the_real_main_after_acceptance() {
    for stage in ["undelivered", "lost"] {
        let lab = Lab::new(stage);
        let a = lab.connect("a");
        let bad = lab.land(&a, &[("api.txt", BAD)]);
        lab.fast();
        lab.enable();
        let script = wrapper(&lab, stage);
        let stopped = lab.through(&script);
        assert_eq!(stopped.code, 0, "{stopped:?}");
        let requests = || {
            fs::read_to_string(lab.root.join("advances"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()["commit"].clone())
                .collect::<Vec<_>>()
        };
        let candidates = requests();
        assert_eq!(candidates.len(), 1);
        assert!(lab.hold(&a));
        if stage == "undelivered" {
            assert_eq!(
                stopped.json["problem"]["reason"], "result_unknown",
                "{stopped:?}"
            );
            assert_eq!(lab.main_commit(), bad);
            assert_eq!(lab.count("Aigit-Park"), 0);
            assert!(lab.reconcile()["stopped"].is_string());
        } else {
            assert!(stopped.json["stopped"].is_string(), "{stopped:?}");
        }
        assert_eq!(lab.main_commit(), candidates[0]);
        lab.settle();
        assert!(lab.hold(&a));
        lab.repair(&a);
        let restored = lab.through(&wrapper(&lab, "lost"));
        assert_eq!(restored.code, 0, "{restored:?}");
        assert!(restored.json["unparked"].is_string(), "{restored:?}");
        let candidates = requests();
        assert_eq!(candidates.len(), 2);
        assert_eq!(lab.main_commit(), candidates[1]);
        let answers = fs::read_to_string(lab.root.join("answers")).unwrap();
        assert_eq!(answers.lines().count(), if stage == "lost" { 2 } else { 1 });
        for line in answers.lines() {
            assert_eq!(
                serde_json::from_str::<Value>(line).unwrap()["advanced"],
                true
            );
        }
        lab.reconcile();
        assert_eq!(lab.count("Aigit-Park"), 1);
        assert_eq!(lab.count("Aigit-Unpark"), 1);
        assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
        assert!(!lab.hold(&a));
    }
}

#[test]
fn restart_reconciles_each_interrupted_step_using_trunk_and_the_hold_journal() {
    for stage in [
        "hold",
        "repair-open",
        "stop-before-advance",
        "stop-after-advance",
        "return-before-advance",
        "return-after-advance",
        "release",
        "catch-up",
        "repair-close",
    ] {
        let lab = Lab::new(stage);
        let a = lab.connect("a");
        let b = lab.connect("b");
        lab.land(&a, &[("api.txt", BAD)]);
        lab.land(&b, &[("api.txt", AFTER_B)]);
        lab.write(&b, "draft.txt", "unfinished\n");
        lab.fast();
        lab.enable();
        let releasing =
            stage.starts_with("return") || ["release", "catch-up", "repair-close"].contains(&stage);
        if releasing {
            let stopped = lab.reconcile();
            assert!(stopped["stopped"].is_string(), "{stopped}");
            lab.settle();
            lab.repair(&a);
        }
        let wrapper = wrapper(&lab, stage);
        let crashed = lab.through(&wrapper);
        assert_eq!(crashed.code, -1, "{stage}: {crashed:?}");
        assert_eq!(fs::read_to_string(lab.root.join("crashed")).unwrap(), stage);
        if stage.ends_with("-after-advance") {
            let answer: Value =
                serde_json::from_slice(&fs::read(lab.root.join("response")).unwrap()).unwrap();
            assert_eq!(answer["advanced"], true, "{stage}: {answer}");
        }
        lab.reconcile();
        lab.settle();
        assert_eq!(lab.count("Aigit-Park"), 1, "{stage}");
        if !releasing {
            assert!(lab.hold(&a) && lab.hold(&b), "{stage}");
            lab.repair(&a);
            lab.reconcile();
        }
        lab.settle();
        assert_eq!(lab.count("Aigit-Unpark"), 1, "{stage}");
        assert_eq!(
            lab.on_main("api.txt"),
            FIXED.replace("beta=initial", "beta=landed").trim_end(),
            "{stage}"
        );
        assert!(!lab.hold(&a) && !lab.hold(&b), "{stage}");
        assert_eq!(lab.read(&b, "draft.txt"), "unfinished\n");
    }
}
