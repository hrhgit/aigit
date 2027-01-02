#[test]
fn a_machine_message_starts_one_fresh_session_per_key_in_a_free_directory() {
    let lab = Lab::new("new-message");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let previous = lab.send("mail", &[]);
    lab.wait(&previous, "done");
    for key in ["machine:1", "machine:2"] {
        let args = [
            "follow-up",
            "--agent",
            "demo",
            "--key",
            key,
            "--text",
            "检查新消息",
        ];
        let sent = lab.card(&args);
        let id = sent.json["card"]
            .as_str()
            .unwrap_or_else(|| panic!("{sent:?}"));
        assert_eq!(lab.card(&args).json["card"], id);
        let card = lab.wait(id, "done");
        assert_eq!(card["message"], key);
        assert!(!card["dir"].as_str().unwrap().is_empty());
        assert_eq!(lab.card(&args).json["card"], id);
    }
    let requests = lab.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    for request in &requests[1..] {
        assert!(request["session"] == "", "{request}");
        assert_eq!(request["model"], "", "{request}");
        assert_eq!(request["effort"], "", "{request}");
        assert!(request["prompt"].as_str().unwrap().contains("检查新消息"));
    }
}

#[test]
fn a_late_message_resumes_only_the_dispatched_session_once() {
    let lab = Lab::new("mail");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("mail", &[]);
    let card = lab.done_with_agent(&first);
    let agent = card["agent"].as_str().unwrap_or_else(|| panic!("{card}"));
    let held =
        aigit_plugin_kit::fsutil::lock_exclusive(&lab.repo.data_dir().join("dispatch/slot-1.lock"))
            .unwrap();
    let args = [
        "follow-up",
        "--agent",
        agent,
        "--key",
        "mail:1",
        "--text",
        "接着检查",
    ];
    let next = lab.card(&args);
    assert_eq!(next.code, 0, "{next:?}");
    let id = next.json["card"].as_str().unwrap();
    let log = lab.repo.data_dir().join(format!("dispatch/{id}.log"));
    wait_for("第一次派工已返回", || {
        log.with_extension("lock").exists()
            && !aigit_plugin_kit::fsutil::probe_lock_busy(&log.with_extension("lock")).unwrap()
    });
    assert_eq!(lab.show(id)["state"], "waiting");
    drop(held);
    lab.card(&["_tick"]);
    assert_eq!(lab.wait(id, "done")["dir"], card["dir"]);
    assert_eq!(lab.card(&args).json["card"], id);
    let none = lab.card(&[
        "follow-up",
        "--agent",
        "codex/boss",
        "--key",
        "mail:2",
        "--text",
        "hello",
    ]);
    assert!(none.json["card"].is_null(), "{none:?}");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[1]["session"], agent.split_once('/').unwrap().1);
    assert!(requests[1]["prompt"].as_str().unwrap().contains("接着检查"));
}

#[test]
fn a_todo_after_session_end_reaches_the_original_dispatched_agent() {
    let lab = Lab::new("late-tell");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("late", &[]);
    let card = lab.done_with_agent(&first);
    let dir = Path::new(card["dir"].as_str().unwrap());
    let session = card["agent"].as_str().unwrap().split_once('/').unwrap().1;
    let args = [
        "card",
        "follow-up",
        "--agent",
        card["agent"].as_str().unwrap(),
        "--key",
        "late",
        "--text",
        "再查一遍",
    ];
    let told = lab.repo.aigit(dir, &args);
    assert_eq!(told["ok"], true, "{told}");
    wait_for("续开原会话", || lab.requests().len() == 2);
    let requests = lab.requests();
    assert_eq!(requests[1]["session"], session);
    assert!(requests[1]["prompt"].as_str().unwrap().contains("再查一遍"));
    lab.card(&["_tick"]);
    assert_eq!(lab.requests().len(), 2);
}
