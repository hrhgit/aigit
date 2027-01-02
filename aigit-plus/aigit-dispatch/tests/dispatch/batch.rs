use super::{Lab, dispatch_bin, fs, json};

#[test]
fn aggregate_status_reuses_card_answer_and_keeps_remote_rows_out_of_local_status() {
    let lab = Lab::new("shared-status");
    let repo = &lab.repo;
    repo.aigit(&repo.repo, &["dispatch", "install"]);
    let input = json!({"ok":true,"sent":[
        {"id":"aaaaaaaa","machine":null,"state":"paused","to":"demo"},
        {"id":"bbbbbbbb","machine":"other","worker_machine":"other","state":"active","running":true},
    ]});
    repo.config(
        "aigit.card.program",
        repo.root.join("missing").to_str().unwrap(),
    );
    let from_card = |all: bool| {
        let mut args = vec!["dispatch", "status", "--from-card"];
        if all {
            args.push("--all-machines");
        }
        let out = repo.aigit_raw(&repo.repo, &args, &[], Some(input.to_string().as_bytes()));
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    let local = from_card(false);
    assert_eq!(local["cards"].as_array().unwrap().len(), 1);
    assert_eq!(local["stopped"][0]["id"], "aaaaaaaa");
    assert_eq!(local["running"], json!([]));
    let all = from_card(true);
    assert_eq!(all["running"][0]["id"], "bbbbbbbb");
    let invalid = repo.aigit_raw(
        &repo.repo,
        &["dispatch", "status", "--from-card"],
        &[],
        Some(br#"{"ok":true}"#),
    );
    assert_ne!(invalid.code, 0);
    let summary = repo.exec(
        dispatch_bin(),
        &repo.repo,
        &["status", "--json"],
        &[("AIGIT_IN_PLUGIN_STATUS", "1")],
        None,
    );
    assert_eq!(summary.code, 0, "{summary:?}");
    assert_eq!(summary.json["installed"], true);
    assert_eq!(summary.json["alarms"], json!([]));
    assert_eq!(summary.json["held"], json!([]));
    assert_ne!(
        repo.aigit_raw(&repo.repo, &["dispatch", "status"], &[], None)
            .code,
        0
    );
}

fn queue_only(lab: &Lab) {
    lab.repo.write_exec(
        lab.repo.bin_dir.join("aigit-save"),
        "#!/bin/sh\ncat >/dev/null\necho '{\"ok\":true}'\n",
    );
    lab.repo.config("aigit-card.ready.save", "v1");
}

fn other_session(lab: &Lab, args: &[&str]) -> super::RunOut {
    lab.repo
        .aigit_raw(&lab.repo.repo, args, &[("AIGIT_AGENT", "demo/boss")], None)
}

#[test]
fn only_the_sender_collecting_a_result_consumes_its_notification() {
    let lab = Lab::new("collect-result");
    lab.sender();
    queue_only(&lab);
    let new = lab.card(&[
        "new", "--goal", "test", "--to", "demo", "--model", "quiet", "--effort", "high",
    ]);
    assert_eq!(new.json["auto_report"], true, "{new:?}");
    let id = new.json["card"]["id"].as_str().unwrap();
    let collect = || lab.card(&["show", id, "--ack"]);
    let waiting = || {
        let status = lab
            .repo
            .aigit(&lab.repo.repo, &["agent", "messages", "--json"]);
        status["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == format!("card-{id}") && n["state"] == "waiting")
    };
    assert_eq!(collect().json["acknowledged"], false);
    assert_eq!(other_session(&lab, &["card", "stop", id]).code, 0);
    assert_eq!(lab.show(id)["state"], "paused");
    let other = other_session(&lab, &["card", "show", id, "--ack"]);
    assert_eq!(other.json["error"], "not_sender", "{other:?}");
    assert!(waiting());
    assert_eq!(collect().json["acknowledged"], true);
    assert_eq!(collect().json["acknowledged"], true);
    assert_eq!(lab.card(&["_tick"]).code, 0);
    assert!(!waiting());
    assert_eq!(lab.card(&["continue", id]).code, 0);
    assert_eq!(other_session(&lab, &["card", "stop", id]).code, 0);
    assert!(waiting());
    assert_eq!(
        other_session(&lab, &["card", "drop", id, "--result", "交回工作"]).code,
        0
    );
    let final_read = collect();
    assert_eq!(final_read.json["card"]["result"], "交回工作");
    assert_eq!(final_read.json["acknowledged"], true);
    assert!(!waiting());
}

#[test]
fn collecting_before_retry_prevents_a_late_report() {
    let lab = Lab::new("collect-before-retry");
    queue_only(&lab);
    let id = lab.send("quiet", &[]);
    let agent = lab.repo.bin_dir.join("aigit-agent");
    let real = lab.repo.bin_dir.join("real-agent");
    fs::rename(&agent, &real).unwrap();
    assert_eq!(other_session(&lab, &["card", "drop", &id]).code, 0);
    assert_eq!(lab.show(&id)["report_pending"], true);
    fs::rename(real, agent).unwrap();
    let read = lab.card(&["show", &id, "--ack"]);
    assert_eq!(read.json["acknowledged"], true, "{read:?}");
    assert_eq!(lab.show(&id)["report_pending"], false);
    assert_eq!(lab.card(&["_tick"]).code, 0);
    let status = lab
        .repo
        .aigit(&lab.repo.repo, &["agent", "messages", "--json"]);
    assert_eq!(status["messages"], json!([]), "{status}");
}

#[test]
fn simultaneous_starts_share_one_lookup_and_skip_occupied_directories() {
    let lab = Lab::new("batch-lookup");
    queue_only(&lab);
    let repo = &lab.repo;
    let first = lab.send("blocked", &[]);
    repo.aigit(&repo.repo, &["dispatch", "run", &first]);
    let paused = lab.show(&first);
    assert_eq!(paused["state"], "paused");
    let a = lab.send("quiet", &[]);
    let b = lab.send("quiet", &[]);
    let spy = repo.bin_dir.join("log-card");
    repo.write_exec(
        &spy,
        r#"#!/bin/sh
echo "$*" >> "$0.calls"
exec aigit-card "$@"
"#,
    );
    repo.config("aigit.card.program", spy.to_str().unwrap());
    repo.aigit(&repo.repo, &["dispatch", "run", &a, &b]);
    let calls = fs::read_to_string(spy.with_extension("calls")).unwrap();
    let both = calls
        .lines()
        .filter(|s| s.starts_with("dispatch-state ") && s.contains(&a) && s.contains(&b));
    assert_eq!(both.count(), 1, "{calls}");
    assert!(
        !calls
            .lines()
            .any(|s| s.starts_with("show ") || s.starts_with("ls ")),
        "{calls}"
    );
    for id in [a, b] {
        let done = lab.show(&id);
        assert_eq!(done["reason"], "done", "{done}");
        assert_ne!(done["dir"], paused["dir"]);
    }
}

#[test]
fn resumed_runs_only_query_the_known_session() {
    let lab = Lab::new("batch-turns");
    queue_only(&lab);
    let repo = &lab.repo;
    repo.config("aigit-dispatch.retry", "0");
    let id = lab.send("flaky", &[]);
    let spy = repo.bin_dir.join("log-turns");
    repo.write_exec(
        &spy,
        r#"#!/bin/sh
if [ "$1" = turns ] && [ "$2" = --since ]; then echo "$*" >> "$0.calls"; fi
exec aigit-agent "$@"
"#,
    );
    repo.config("aigit.agent.program", spy.to_str().unwrap());
    let git = repo.repo.join(".git");
    repo.aigit(&git, &["dispatch", "run", &id]);
    let done = lab.show(&id);
    assert_eq!(done["reason"], "done", "{done}");
    assert_eq!(done["turns_available"], true);
    let from_git = lab.card_at(&git, &["show", &id]);
    assert_eq!(
        from_git.json["card"]["turns_available"], true,
        "{from_git:?}"
    );
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let session = requests[1]["session"].as_str().unwrap();
    let dir = format!("--dir {}", done["dir"].as_str().unwrap());
    let agent = format!("--agent demo/{session}");
    let calls = fs::read_to_string(spy.with_extension("calls")).unwrap();
    assert!(calls.lines().all(|s| s.contains(&dir)), "{calls}");
    // 认本轮的请求要比条数，所以取原会话这段时间的全部记录，不带 --last。
    assert!(calls.lines().any(|s| !s.contains("--agent")), "{calls}");
    assert!(calls.lines().any(|s| s.contains(&agent)), "{calls}");
}

#[test]
fn claim_rechecks_a_directory_taken_since_the_batch_read() {
    let lab = Lab::new("stale-dir");
    queue_only(&lab);
    let a = lab.send("quiet", &[]);
    let b = lab.send("quiet", &[]);
    let read = lab.card(&["dispatch-state", &a, &b]);
    assert_eq!(read.code, 0, "{read:?}");
    assert_eq!(read.json["claimed"], json!([]));
    let dir = lab.repo.connect("shared");
    let claim = |id: &str| {
        let revision = read.json["cards"][id]["dispatch_revision"]
            .as_str()
            .unwrap();
        lab.card(&[
            "start",
            id,
            "--expect",
            revision,
            "--dir",
            dir.to_str().unwrap(),
        ])
    };
    assert_eq!(claim(&a).code, 0);
    assert_eq!(lab.card(&["stop", &a]).code, 0);
    let refused = claim(&b);
    assert_eq!(refused.json["error"], "changed", "{refused:?}");
    assert_eq!(lab.show(&b)["state"], "waiting");
    let again = lab.card(&["dispatch-state", &b]);
    assert_eq!(again.json["claimed"], json!([dir]));
}

#[test]
fn pending_reports_are_left_for_the_sender_without_asking_if_it_is_running() {
    let lab = Lab::new("batch-report");
    queue_only(&lab);
    let a = lab.send("quiet", &["--by", "demo/boss"]);
    let b = lab.send("quiet", &["--by", "demo/boss"]);
    let spy = lab.repo.bin_dir.join("log-agent");
    lab.repo.write_exec(
        &spy,
        r#"#!/bin/sh
case "$1" in
  sessions) test -f "$0.ready" || exit 1
          echo "$*" >> "$0.calls"
          echo '{"ok":true,"dirs":[]}' ;;
  say)    test -f "$0.ready" || exit 1
          echo say >> "$0.calls"
          echo '{"ok":true}' ;;
  *)      exec aigit-agent "$@" ;;
esac
"#,
    );
    lab.repo
        .config("aigit.agent.program", spy.to_str().unwrap());
    for id in [&a, &b] {
        let out = lab.card(&["drop", id]);
        assert_eq!(out.json["card"]["report_pending"], true, "{out:?}");
    }
    fs::write(spy.with_extension("ready"), "").unwrap();
    let out = lab.card(&["_tick"]);
    assert_eq!(out.code, 0, "{out:?}");
    let calls = fs::read_to_string(spy.with_extension("calls")).unwrap();
    // 发卡的会话结束了也留着给它，所以不用先查它还在不在。
    assert_eq!(calls.lines().collect::<Vec<_>>(), ["say", "say"]);
}
