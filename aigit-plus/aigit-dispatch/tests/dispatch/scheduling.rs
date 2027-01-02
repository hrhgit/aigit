#[test]
fn cards_run_side_by_side_and_reuse_free_directories() {
    let lab = Lab::new("slots");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let ids = [lab.send("waits", &[]), lab.send("waits", &[])];
    let dirs = ids
        .each_ref()
        .map(|id| lab.wait(id, "active")["dir"].clone());
    assert_ne!(dirs[0], dirs[1]);
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["running"].as_array().unwrap().len(), 2, "{status}");
    assert_eq!(status["interrupted"], json!([]));

    // 等两张都做完才开工。
    let after = lab.send("quiet", &["--after", &ids[0], "--after", &ids[1]]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    for id in &ids {
        lab.wait(id, "done");
    }
    let third = lab.wait(&after, "done");
    assert!(dirs.contains(&third["dir"]), "{third}");
    assert_eq!(lab.requests().len(), 3);
}

#[test]
fn a_service_without_the_user_path_still_finds_the_agent() {
    let lab = Lab::new("path");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let tools = lab.repo.root.join("tools");
    fs::create_dir(&tools).unwrap();
    lab.repo
        .write_exec(tools.join("only-here"), "#!/bin/sh\necho 找到了\n");
    let path = format!("{}:/usr/bin:/bin", tools.display());
    lab.repo.config("aigit-dispatch.path", &path);
    // A service can repeat the installation without the user's tool directory.
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("finds", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["state"], "closed");
    let log = fs::read_to_string(card["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("找到了"), "{log}");
}

#[test]
fn a_broken_run_is_reported_and_holds_back_what_waits_for_it() {
    let lab = Lab::new("fail");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("breaks", &[]);
    let waiting = lab.send("quiet", &["--after", &id]);
    let card = lab.wait(&id, "failed");
    let result = card["result"].as_str().unwrap();
    assert!(
        result.contains("没有额度了") && result.contains(".log"),
        "{card}"
    );
    assert_eq!(lab.show(&waiting)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    lab.repo.aigit(&lab.repo.repo, &["dispatch", "uninstall"]);
    assert_eq!(
        lab.card(&["edit", &waiting, "--model", "m"]).json["error"],
        "no_dispatcher"
    );
    assert_eq!(
        lab.card(&["drop", &waiting]).json["card"]["reason"],
        "dropped"
    );
}

/// agent 已经退出，改动却和主干撞上了：给原来的会话发后续消息，落了地才算做完。
#[test]
fn a_conflict_after_the_agent_left_goes_back_to_the_same_session() {
    let lab = Lab::new("clash");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("clashes", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "解好了", "{card}");
    assert_eq!(lab.repo.on_main("a.txt"), "both");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[0]["session"] == "" && requests[1]["session"].is_string());
    let prompt = requests[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("a.txt") && prompt.contains(&id), "{prompt}");
}

#[test]
fn a_crashed_agent_is_retried_and_unlanded_work_is_never_called_done() {
    let lab = Lab::new("retry");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab.repo.config("aigit-dispatch.retry", "0,0");
    let id = lab.send("flaky", &[]);
    lab.wait(&id, "done");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1]["prompt"].as_str().unwrap().contains("断网了"));

    let id = lab.send("stubborn", &[]);
    let card = lab.wait(&id, "failed");
    let result = card["result"].as_str().unwrap();
    assert!(
        result.starts_with("没管落地") && result.contains("没有落到主干"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 5);
    // 留着没落地改动的目录不给别的卡用。
    let next = lab.send("quiet", &[]);
    assert_ne!(lab.wait(&next, "done")["dir"], card["dir"]);
}
