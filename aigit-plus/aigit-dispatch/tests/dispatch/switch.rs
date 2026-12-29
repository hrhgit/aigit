use super::Lab;

fn setup(name: &str) -> Lab {
    let lab = Lab::new(name);
    let agent = lab.repo.bin_dir.join("aigit-agent");
    std::fs::rename(&agent, lab.repo.bin_dir.join("aigit-agent-real")).unwrap();
    lab.repo.write_exec(&agent, r#"#!/bin/sh
if [ "$1" = start ]; then
    shift 2
    while [ $# -gt 0 ]; do
        case "$1" in
            --unattended) shift; continue ;;
            --model) model="$2" ;;
            --effort) effort="$2" ;;
            --resume) session="$2" ;;
            --speed) speed="$2" ;;
        esac
        shift 2
    done
    printf '{"model":"%s","effort":"%s","session":"%s","speed":"%s"}\n' "$model" "$effort" "$session" "$speed" >> "$0-demo.requests"
    exec "$0-demo" native "$model" "$session" "$AIGIT_CARD_ID"
fi
exec "$0-real" "$@"
"#);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab
}

#[test]
fn continue_changes_settings_in_the_same_session_and_confirms_only_this_run() {
    let lab = setup("switch");
    let id = lab.send("switch", &[]);
    let first = lab.wait(&id, "blocked");
    assert_eq!(first["launch"]["confirmed"], false);
    let resumed = lab.card(&[
        "continue", &id, "--model", "switched", "--effort", "xhigh", "--speed", "standard",
        "--say", "继续",
    ]);
    assert_eq!(resumed.code, 0, "{resumed:?}");
    let done = lab.wait(&id, "done");
    assert_eq!(done["agent"], first["agent"]);
    assert_eq!(done["dir"], first["dir"]);
    assert_eq!(done["launch"]["confirmed"], true);
    assert_eq!(done["launch"]["model"], "switched");
    assert_eq!(done["launch"]["effort"], "xhigh");
    assert_eq!(done["launch"]["speed"], "standard");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["model"], "switched");
    assert_eq!(requests[1]["effort"], "xhigh");
    assert_eq!(requests[1]["speed"], "standard");
    assert!(requests[1]["session"].is_string());
    assert_eq!(
        lab.repo
            .git(&lab.repo.repo, &["show", "refs/aigit/main:kept.txt"]),
        "saved"
    );
}

#[test]
fn rejected_fast_mode_pauses_once_with_a_command_to_resume() {
    let lab = setup("fast-refusal");
    let id = lab.send("switch", &[]);
    lab.wait(&id, "blocked");
    let resumed = lab.card(&["continue", &id, "--model", "refused", "--speed", "fast"]);
    assert_eq!(resumed.code, 0, "{resumed:?}");
    let paused = lab.wait(&id, "blocked");
    assert_eq!(paused["launch"]["error"], "service_tier_not_allowed");
    assert_eq!(paused["launch"]["confirmed"], false);
    assert!(
        paused["result"]
            .as_str()
            .unwrap()
            .contains(&format!("aigit card continue {id} --speed standard"))
    );
    assert_eq!(lab.requests().len(), 2);
    assert_eq!(lab.requests()[1]["speed"], "fast");
}

#[test]
fn explicit_change_without_any_session_cannot_start_a_new_one() {
    let lab = setup("no-session-switch");
    let id = lab.send("breaks", &[]);
    let first = lab.wait(&id, "failed");
    assert!(first["agent"].is_null());
    let resumed = lab.card(&["continue", &id, "--model", "quiet"]);
    assert_eq!(resumed.json["error"], "no_session", "{resumed:?}");
    assert_eq!(lab.requests().len(), 1);
    assert_eq!(lab.show(&id)["model"], "breaks");
}

#[test]
fn new_speed_is_explicit_and_unreported_settings_are_unknown() {
    let lab = setup("new-speed");
    let id = lab.send("quiet", &["--speed", "standard"]);
    let done = lab.wait(&id, "done");
    assert_eq!(done["speed"], "standard");
    assert_eq!(done["launch"]["confirmed"], false);
    assert!(done["launch"]["reason"].is_string());
    assert_eq!(lab.requests()[0]["speed"], "standard");
}

#[test]
fn inherited_fast_rejection_suggests_standard_and_does_not_retry() {
    for (model, code, reason) in [
        ("refused", "service_tier_not_allowed", "宿主拒绝快速模式"),
        (
            "inherited_forbidden",
            "fast_request_forbidden",
            "具体原因未知",
        ),
    ] {
        let lab = setup(model);
        let id = lab.send("switch", &[]);
        let first = lab.wait(&id, "blocked");
        let resumed = lab.card(&["continue", &id, "--model", model]);
        assert_eq!(resumed.code, 0, "{resumed:?}");
        let stopped = lab.wait(&id, "blocked");
        assert_eq!(stopped["agent"], first["agent"]);
        assert!(stopped["speed"].is_null());
        assert_eq!(stopped["launch"]["speed"], "fast");
        assert_eq!(stopped["launch"]["error"], code);
        assert_eq!(stopped["launch"]["confirmed"], false);
        let result = stopped["result"].as_str().unwrap();
        assert!(result.contains(reason), "{stopped}");
        assert!(
            result.contains(&format!("aigit card continue {id} --speed standard")),
            "{stopped}"
        );
        assert_eq!(lab.requests().len(), 2);
        assert_eq!(lab.requests()[1]["speed"], "");
    }
}
