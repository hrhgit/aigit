use super::*;

fn append(lab: &Lab, id: &str, goal: &str) -> Value {
    let out = lab.card(&[
        "new",
        "--append",
        id,
        "--goal",
        goal,
        "--done-when",
        "检查结果",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    out.json["card"].clone()
}

#[test]
fn queued_and_completed_cards_resume_the_same_session_with_distinct_results() {
    let lab = Lab::new("append");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("slow", &[]);
    lab.wait(&first, "active");
    let second = append(&lab, &first[..6], "第二项");
    assert_eq!(second["waiting_for"], json!([first]));
    assert_eq!(second["append"], first);
    assert_eq!(second["dir"], "");
    assert!(second["agent"].is_null());
    let second_id = second["id"].as_str().unwrap();
    let third = append(&lab, &first, "第三项");
    assert_eq!(third["append"], second_id);
    assert_eq!(lab.requests().len(), 1);
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    let original = lab.done_with_agent(&first);
    let second = lab.wait(second_id, "done");
    let third = lab.wait(third["id"].as_str().unwrap(), "done");
    let fourth = append(&lab, third["id"].as_str().unwrap(), "第四项");
    let fourth = lab.wait(fourth["id"].as_str().unwrap(), "done");
    let requests = lab.requests();
    assert_eq!(requests.len(), 4);
    let session = original["agent"]
        .as_str()
        .unwrap()
        .strip_prefix("demo/")
        .unwrap();
    for (card, request) in [second, third, fourth].iter().zip(&requests[1..]) {
        assert_eq!(card["agent"], original["agent"]);
        assert_eq!(card["dir"], original["dir"]);
        assert_ne!(card["execution"], original["execution"]);
        assert_eq!(card["execution_results"].as_array().unwrap().len(), 1);
        assert_eq!(request["session"], session);
        assert_eq!(request["model"], "slow");
        let prompt = request["prompt"].as_str().unwrap();
        assert!(prompt.contains(card["goal"].as_str().unwrap()), "{prompt}");
        assert!(prompt.contains("检查结果"));
        assert!(prompt.contains(card["id"].as_str().unwrap()));
    }
    assert_eq!(
        lab.show(&first)["execution_results"],
        original["execution_results"]
    );
}

#[test]
fn stopped_predecessor_waits_and_editing_dependencies_keeps_the_session_link() {
    let lab = Lab::new("append-paused");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let manual = lab.card(&["new", "--goal", "额外条件"]).json["card"]["id"].clone();
    let other = manual.as_str().unwrap();
    let refused = lab.card(&["new", "--append", other, "--goal", "手工卡"]);
    assert_eq!(refused.json["error"], "not_dispatched");
    let id = lab.send("blocked", &[]);
    lab.wait(&id, "blocked");
    let queued = append(&lab, &id, "后续");
    let next = queued["id"].as_str().unwrap();
    let edit = lab.card(&["edit", next, "--after", other]);
    assert_eq!(edit.json["card"]["after"], json!([other, id]));
    assert_eq!(lab.card(&["done", other, "--result", "完成"]).code, 0);
    assert_eq!(lab.show(next)["waiting_for"], json!([id]));
    assert_eq!(lab.card(&["drop", &id]).code, 0);
    lab.wait(next, "blocked");
    assert_eq!(lab.requests().len(), 1);
}

#[test]
fn missing_session_never_opens_a_new_one() {
    let lab = Lab::new("append-missing");
    // 直接用派工接口模拟一张没拿到会话号的卡。新底座启动成功必有会话号。
    lab.repo.write_exec(
        lab.repo.bin_dir.join("aigit-save"),
        "#!/bin/sh\ncat >/dev/null\necho '{\"ok\":true}'\n",
    );
    lab.repo.config("aigit-card.ready.save", "v1");
    let first = lab.send("waits", &[]);
    let dir = lab.repo.connect("first");
    let started = lab.card(&["start", &first, "--dir", dir.to_str().unwrap()]);
    assert_eq!(started.code, 0, "{started:?}");
    let second = append(&lab, &first, "排队");
    let revision = started.json["card"]["dispatch_revision"].as_str().unwrap();
    let ended = lab.card(&["end", &first, "--expect", revision]);
    assert_eq!(ended.code, 0, "{ended:?}");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab.card(&["_tick"]);
    lab.wait(&first, "done");
    let stopped = lab.wait(second["id"].as_str().unwrap(), "blocked");
    assert!(stopped["result"].as_str().unwrap().contains("会话"));
    let out = lab.card(&["new", "--append", &first, "--goal", "再试"]);
    assert_eq!(out.json["error"], "no_session", "{out:?}");
    assert!(lab.requests().is_empty());
}
