use crate::common::{AFTER_B, BAD, FIXED, Lab, OLD};
use serde_json::Value;
use std::fs;

/// Interpose only on the first advance. Forward it to the real CLI and keep
/// the real result for assertions while the worker retries.
pub fn race(lab: &Lab, run_other_landing: impl FnOnce() -> String) -> Value {
    let wrapper = lab.wrapper(
        r#"
case " $* " in
    *" request "*)
        request=$(cat)
        case "$request" in
            *'"op":"advance"'*)
                if mkdir "$root/gate" 2>/dev/null; then
                    printf '%s' "$request" > "$root/gate/candidate"
                    remaining=2000
                    while [ ! -f "$root/gate/go" ] && [ "$remaining" -gt 0 ]; do
                        remaining=$((remaining - 1))
                        sleep 0.01
                    done
                    [ -f "$root/gate/go" ] || exit 1
                    status=0
                    printf '%s' "$request" | "$real" "$@" > "$root/gate/result" || status=$?
                    git rev-parse --git-dir >/dev/null
                    git rev-parse refs/aigit/main > "$root/gate/main-after"
                    cat "$root/gate/result"
                    exit "$status"
                fi
                ;;
        esac
        printf '%s' "$request" | "$real" "$@"
        ;;
    *) exec "$real" "$@" ;;
esac
"#,
    );
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| lab.through(&wrapper));
        let gate = lab.root.join("gate");
        lab.wait("worker is about to advance the judged tree", || {
            gate.join("candidate").is_file()
        });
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
    let wrapper = lab.wrapper(
        r#"
case " $* " in
    *" request "*)
        request=$(cat)
        case "$request" in
            *'"op":"advance"'*)
                printf '%s' "$request" > "$root/request"
                kill -KILL "$PPID"
                remaining=2000
                while [ ! -f "$root/go" ] && [ "$remaining" -gt 0 ]; do
                    remaining=$((remaining - 1))
                    sleep 0.01
                done
                [ -f "$root/go" ] || exit 1
                printf '%s' "$request" | "$real" "$@" > "$root/response"
                exit 0
                ;;
        esac
        printf '%s' "$request" | "$real" "$@"
        ;;
    *) exec "$real" "$@" ;;
esac
"#,
    );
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
        let wrapper = lab.wrapper(&format!(
            r#"
stage='{stage}'
case " $* " in
    *" request "*)
        request=$(cat)
        case "$request" in
            *'"op":"advance"'*)
                case "$stage" in *-before-advance) kill -KILL "$PPID"; exit 0 ;; esac
                printf '%s' "$request" | "$real" "$@"
                case "$stage" in *-after-advance) kill -KILL "$PPID" ;; esac
                exit 0
                ;;
        esac
        printf '%s' "$request" | "$real" "$@"
        ;;
    *" hold --release "*) "$real" "$@"; [ "$stage" != release ] || kill -KILL "$PPID" ;;
    *" hold park-"*) "$real" "$@"; [ "$stage" != hold ] || kill -KILL "$PPID" ;;
    *" test repair-close "*) "$real" "$@"; [ "$stage" != repair-close ] || kill -KILL "$PPID" ;;
    *" test repair-open "*) "$real" "$@"; [ "$stage" != repair-open ] || kill -KILL "$PPID" ;;
    *" publish --catch-up "*) "$real" "$@"; [ "$stage" != catch-up ] || kill -KILL "$PPID" ;;
    *) exec "$real" "$@" ;;
esac
"#
        ));
        let crashed = lab.through(&wrapper);
        assert_eq!(crashed.code, -1, "{stage}: {crashed:?}");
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
