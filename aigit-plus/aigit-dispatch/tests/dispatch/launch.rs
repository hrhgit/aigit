#[test]
fn a_published_card_starts_the_named_agent_and_ends_with_its_result() {
    let lab = Lab::new("run");
    let refused = lab.card(&[
        "new", "--goal", "x", "--to", "demo", "--model", "m", "--effort", "high",
    ]);
    assert_eq!(refused.json["error"], "no_dispatcher", "{refused:?}");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let partial = lab.card(&["new", "--goal", "x", "--to", "demo", "--effort", "high"]);
    assert_eq!(partial.json["error"], "usage", "{partial:?}");

    let mine = lab.card(&["new", "--goal", "我自己的"]).json["card"]["id"].clone();
    let id = lab.send(
        "writes",
        &[
            "--file",
            "made.txt",
            "--bound",
            "不推送",
            "--bound",
            "不改内核",
        ],
    );
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "写好了");
    assert_eq!(card["by"], "codex/boss");
    assert_eq!(card["actual"], json!(["made.txt"]), "{card}");
    assert_eq!(card["landed"].as_array().unwrap().len(), 1, "{card}");
    assert_eq!(card["live_landings"], card["landed"]);
    assert_eq!(lab.repo.on_main("made.txt"), "done");
    assert_eq!(lab.show(mine.as_str().unwrap())["state"], "active");

    let request = &lab.requests()[0];
    assert_eq!(request["model"], "writes");
    assert_eq!(request["effort"], "high");
    assert_eq!(request["unattended"], true);
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains(&id) && prompt.contains("made.txt"));
    assert!(prompt.contains("--blocked"), "{prompt}");
    assert!(prompt.contains("- 不推送\n- 不改内核"), "{prompt}");
    assert_eq!(card["bounds"], json!(["不推送", "不改内核"]));
    // 发卡会话的身份不能带给干活的。
    let log = fs::read_to_string(card["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("agent=[]"), "{log}");
}
