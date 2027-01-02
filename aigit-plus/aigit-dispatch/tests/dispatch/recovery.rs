#[test]
fn git_dir_dispatch_status_answers() {
    let lab = Lab::new("git-status");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let git = lab.repo.repo.join(".git");
    let status = lab.repo.aigit(&git, &["dispatch", "status", "--json"]);
    assert_eq!(status["ok"], true);
    assert_eq!(status["installed"], true);
}

#[test]
fn git_dir_drop_still_notifies_the_sender_with_an_inherited_agent() {
    let lab = Lab::new("git-drop");
    lab.sender();
    let repo = &lab.repo.repo;
    lab.repo.aigit(repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    let id = lab.send("mail", &["--after", first.as_str().unwrap()]);
    let out = lab.card_at(&repo.join(".git"), &["drop", &id]);
    assert_eq!(out.code, 0, "{out:?}");
    let status = lab
        .repo
        .aigit(repo, &["agent", "messages", "--to", "codex/boss", "--json"]);
    assert_eq!(
        status["messages"][0]["key"],
        format!("card-{id}"),
        "{status}"
    );
    assert_eq!(lab.show(first.as_str().unwrap())["state"], "active");
}

#[test]
fn git_dir_tick_starts_a_queued_card() {
    let lab = Lab::new("git-queued");
    let repo = &lab.repo.repo;
    lab.repo.aigit(repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    let id = lab.send("mail", &["--after", first.as_str().unwrap()]);
    // 错过前置任务完成时的通知，只靠后台定时核对开工。
    lab.repo.aigit(repo, &["dispatch", "uninstall"]);
    let done = lab.card(&["done", "--result", "完成"]);
    assert_eq!(done.code, 0, "{done:?}");
    lab.repo.aigit(repo, &["dispatch", "install"]);
    assert_eq!(lab.show(&id)["state"], "waiting");
    assert!(lab.requests().is_empty());

    lab.repo.aigit(&repo.join(".git"), &["card", "_tick"]);
    assert_eq!(lab.wait(&id, "done")["result"], "收到");
    assert_eq!(lab.requests().len(), 1);
}

#[test]
fn an_interrupted_card_is_picked_up_again() {
    let lab = Lab::new("killed");
    check_interrupted_card(&lab, &lab.repo.repo);
}

#[test]
fn git_dir_tick_resumes_an_interrupted_card() {
    let lab = Lab::new("git-killed");
    check_interrupted_card(&lab, &lab.repo.repo.join(".git"));
}

/// 派工进程没了：agent 还在就等它，它也退出了才续上原来的会话。
fn check_interrupted_card(lab: &Lab, cwd: &Path) {
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("killed", &[]);
    let mark = |name: &str| format!("{}.{name}", lab.host.display());
    wait_for("agent 开工", || Path::new(&mark("up")).exists());
    let pattern = format!("aigit-dispatch run {id}");
    let killed = std::process::Command::new("pkill")
        .args(["-9", "-f", &pattern])
        .status()
        .unwrap();
    assert!(killed.success());
    // 没有新卡也没有新请求，定时核对就能接手。
    let poke = || {
        let out = lab.card_at(cwd, &["_tick"]);
        assert_eq!(out.code, 0, "{out:?}");
    };
    poke();
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["running"].as_array().unwrap().len(), 1, "{status}");
    assert_eq!(lab.requests().len(), 1);

    fs::write(mark("go"), "").unwrap();
    wait_for("续上", || {
        poke();
        lab.requests().len() == 2
    });
    let card = lab.wait(&id, "done");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1]["session"].is_string(), "{requests:?}");
    assert!(requests[1]["prompt"].as_str().unwrap().contains("断了"));
    assert!(card["dir"].as_str().unwrap().ends_with("/1"), "{card}");
}
