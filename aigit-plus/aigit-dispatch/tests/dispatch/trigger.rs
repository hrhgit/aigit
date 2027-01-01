use super::*;

fn lab(name: &str) -> Lab {
    let lab = Lab::new(name);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab
}
fn watch(lab: &Lab, condition: &[&str]) -> String {
    let args = [
        &[
            "watch",
            "new",
            "--goal",
            "复核",
            "--plan",
            "说明原因",
            "--to",
            "demo",
            "--model",
            "mail",
            "--effort",
            "high",
        ][..],
        condition,
    ]
    .concat();
    let out = lab.card(&args);
    assert_eq!(out.code, 0, "{out:?}");
    out.json["rule"]["id"].as_str().unwrap().into()
}
fn tick(lab: &Lab) {
    let out = lab.card_at(&lab.repo.repo.join(".git"), &["_tick"]);
    assert_eq!(out.code, 0, "{out:?}");
}
fn rule(lab: &Lab, id: &str) -> Value {
    let out = lab.card(&["watch", "ls"]);
    out.json["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
        .clone()
}
fn latest(lab: &Lab, id: &str) -> Value {
    let r = rule(lab, id);
    lab.wait(r["last_card"].as_str().expect("应已触发"), "done")
}
#[test]
fn clock_and_recurring_schedule_survive_separate_processes() {
    let lab = lab("watch-clock");
    let future = watch(&lab, &["--at", "2099-01-01T08:00:00+08:00"]);
    let once = watch(&lab, &["--at", "2020-01-01T00:00:00Z"]);
    let repeat = watch(&lab, &["--every", "1s"]);
    lab.card(&["watch", "stop", &repeat]);
    tick(&lab);
    latest(&lab, &once);
    assert_eq!(rule(&lab, &future)["condition"]["at"], 4070908800_i64);
    assert_eq!(rule(&lab, &repeat)["count"], 0);
    lab.card(&["watch", "continue", &repeat]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    tick(&lab);
    let first = latest(&lab, &repeat);
    std::thread::sleep(std::time::Duration::from_secs(1));
    tick(&lab);
    let second = latest(&lab, &repeat);
    assert_ne!(first["id"], second["id"]);
    assert_eq!(rule(&lab, &once)["count"], 1);
    assert_eq!(rule(&lab, &future)["count"], 0);
    assert_eq!(lab.card(&["watch", "drop", &repeat]).code, 0);
    assert_eq!(lab.requests().len(), 3);
}
#[test]
fn completed_and_overdue_watchers_ignore_their_own_cards() {
    let lab = lab("watch-cards");
    let completed = watch(&lab, &["--completed", "*"]);
    let overdue = watch(&lab, &["--overdue", "*", "--estimate", "1s"]);
    let work = lab.send("slow", &[]);
    lab.wait(&work, "active");
    std::thread::sleep(std::time::Duration::from_secs(1));
    tick(&lab);
    let follow = latest(&lab, &overdue);
    let running = lab.show(&work);
    assert_eq!(running["state"], "active");
    assert_ne!(follow["dir"], running["dir"]);
    tick(&lab);
    assert_eq!(rule(&lab, &completed)["count"], 0);
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    lab.wait(&work, "done");
    tick(&lab);
    let card = latest(&lab, &completed);
    assert_eq!(card["watch"]["key"], work);
    let another = lab.send("mail", &[]);
    lab.wait(&another, "done");
    tick(&lab);
    latest(&lab, &completed);
    assert_eq!(rule(&lab, &completed)["count"], 2);
    assert_eq!(rule(&lab, &overdue)["count"], 1);
}
#[test]
fn repeated_failure_rearms_only_after_recovery() {
    let lab = lab("watch-tests");
    let test = lab.repo.bin_dir.join("aigit-fix");
    lab.repo.write_exec(
        &test,
        r#"#!/bin/sh
[ "$*" = "status --source test --json" ] || exit 1
echo read >> "$0.calls"
cat "$0.status"
"#,
    );
    let mut episode = 1;
    let mut status = |failed: bool, unverified: bool| {
        let mut row = json!({"ok":true,"failures":[]});
        if failed {
            row["failures"] = json!([{"block":"api","state":"failing","since_commit":"abc123","unverified":unverified,"failed_tests":["orders::list"],"timed_out":false,"claimed":false,"keys":[format!("test:{episode}:api")]}]);
        } else {
            episode += 1;
        }
        fs::write(test.with_extension("status"), row.to_string()).unwrap();
    };
    let exact = watch(&lab, &["--test-failed", "orders::list"]);
    let unrelated = watch(&lab, &["--test-failed", "orders"]);
    status(true, true);
    tick(&lab);
    assert_eq!(rule(&lab, &exact)["count"], 0);
    status(true, false);
    tick(&lab);
    let first = latest(&lab, &exact);
    status(true, true);
    tick(&lab);
    status(true, false);
    tick(&lab);
    assert_eq!(rule(&lab, &exact)["count"], 1);
    status(false, false);
    tick(&lab);
    status(true, false);
    tick(&lab);
    let second = latest(&lab, &exact);
    assert_ne!(first["id"], second["id"]);
    assert_eq!(rule(&lab, &unrelated)["count"], 0);
    assert_eq!(
        fs::read_to_string(test.with_extension("calls"))
            .unwrap()
            .lines()
            .count(),
        6
    );
    let requests = lab.requests();
    assert_eq!(requests.len(), 2);
    let prompt = requests[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("说明原因") && prompt.contains("orders::list") && prompt.contains("abc123"),
        "{prompt}"
    );
}

#[test]
fn recovered_rule_appends_to_the_original_session_without_replaying_a_card() {
    let lab = lab("watch-recover");
    let first = lab.send("mail", &[]);
    let original = lab.done_with_agent(&first);
    let out = lab.card(&[
        "watch",
        "new",
        "--completed",
        &first,
        "--append",
        &first,
        "--goal",
        "再查一次",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    let id = out.json["rule"]["id"].as_str().unwrap();
    let progress = lab.repo.data_dir().join("card/watch/rules.json");
    let before = fs::read(&progress).unwrap();
    tick(&lab);
    let next = latest(&lab, id);
    assert_eq!(next["agent"], original["agent"]);
    assert_eq!(next["append"], first);
    fs::write(&progress, before).unwrap();
    tick(&lab);
    let recovered = rule(&lab, id);
    assert_eq!(recovered["count"], 1);
    assert_eq!(recovered["last_card"], next["id"]);
    assert_eq!(recovered["active"], false);
    assert_eq!(lab.requests().len(), 2);
}
