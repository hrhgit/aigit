/// 叫停的当场停下、不会被自动续上，叫继续时回到原来的会话，并听到补充的话。
#[test]
fn a_stopped_card_stays_stopped_until_it_is_continued() {
    let lab = Lab::new("stop");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let up = format!("{}.up", lab.host.display());
    let working = || {
        let found = std::process::Command::new("pgrep")
            .args(["-f", &format!("{} native", lab.host.display())])
            .output()
            .unwrap();
        !found.stdout.is_empty()
    };
    let id = lab.send("killed", &[]);
    wait_for("agent 开工", || Path::new(&up).exists());
    assert!(working());
    let after = lab.send("writes", &["--after", &id]);
    let early = lab.card(&["continue", &id]);
    assert_eq!(early.json["error"], "not_stopped", "{early:?}");
    let out = lab.card(&["stop", &id]);
    assert_eq!((out.code, &out.json["note"]), (0, &Value::Null), "{out:?}");
    assert!(!working());
    lab.card(&["_tick"]);
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["stopped"][0]["id"], *id, "{status}");
    assert_eq!(status["interrupted"], json!([]), "{status}");
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    let edited = lab.card(&[
        "edit",
        &id,
        "--goal",
        "更新后的目标",
        "--done-when",
        "检查新的要求",
    ]);
    assert_eq!(edited.code, 0, "{edited:?}");
    let out = lab.card(&["continue", &id, "--say", "换个做法"]);
    assert_eq!(out.code, 0, "{out:?}");
    lab.wait(&id, "done");
    lab.wait(&after, "done");
    let again = &lab.requests()[1];
    assert!(again["session"].is_string(), "{again}");
    let prompt = again["prompt"].as_str().unwrap();
    for text in ["换个做法", "更新后的目标", "检查新的要求"] {
        assert!(prompt.contains(text), "{prompt}");
    }

    // 派工的进程先没了也停得下，放弃的一起停。
    fs::remove_file(&up).unwrap();
    let id = lab.send("killed", &[]);
    wait_for("第二个开工", || Path::new(&up).exists());
    let pattern = format!("aigit-dispatch run {id}");
    std::process::Command::new("pkill")
        .args(["-9", "-f", &pattern])
        .status()
        .unwrap();
    assert!(working());
    let out = lab.card(&["drop", &id]);
    assert_eq!((out.code, &out.json["note"]), (0, &Value::Null), "{out:?}");
    assert!(!working());
}

/// 没做成的也能继续，比如额度回来了。
#[test]
fn a_failed_card_can_be_continued() {
    let lab = Lab::new("again");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("runsout", &[]);
    lab.wait(&id, "failed");
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    let out = lab.card(&["continue", &id]);
    assert_eq!(out.code, 0, "{out:?}");
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "有额度了");
    let requests = lab.requests();
    assert!(requests.last().unwrap()["session"].is_string());
    let closed = lab.card(&["continue", &id]);
    assert_eq!(closed.json["error"], "closed", "{closed:?}");
}

#[test]
fn blocked_exit_never_releases_the_next_card_until_resumed_and_done() {
    let lab = Lab::new("blocked");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("blocked", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let paused = lab.wait(&id, "blocked");
    assert_eq!(paused["result"], "等决定");
    lab.card(&["_tick"]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);
    let resumed = lab.card(&["continue", &id]);
    assert_eq!(resumed.json["card"]["state"], "waiting");
    let done = lab.wait(&id, "done");
    assert_eq!(done["dir"], paused["dir"]);
    assert_eq!(done["result"], "已解决");
    lab.wait(&after, "done");
    assert!(lab.requests()[1]["session"].is_string());
}

#[test]
fn waiting_mid_task_keeps_the_original_session_and_directory() {
    let lab = Lab::new("depends");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    fs::write(lab.host.with_extension("after"), first.as_str().unwrap()).unwrap();
    let id = lab.send("depends", &[]);
    let waiting = wait_for_ok("开工后等待", || {
        let card = lab.show(&id);
        if card["waiting_for"] == json!([first]) {
            Ok(card)
        } else {
            Err(card)
        }
    });
    assert_eq!(waiting["state"], "waiting");
    lab.card(&["done", "--result", "完成"]);
    let done = lab.wait(&id, "done");
    assert_eq!(done["dir"], waiting["dir"]);
    assert_eq!(done["result"], "接着完成");
    assert!(lab.requests()[1]["session"].is_string());
}

#[test]
fn exit_without_result_blocks_card_with_last_message_and_holds_dependents() {
    let lab = Lab::new("no-result");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("silent", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let paused = lab.wait(&id, "blocked");
    assert!(
        paused["result"]
            .as_str()
            .is_some_and(|r| r.contains("缺权限，没法做")),
        "{paused}"
    );
    lab.card(&["_tick"]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    // 继续并写结果后才放行后续卡。
    let resumed = lab.card(&["continue", &id]);
    assert_eq!(resumed.code, 0, "{resumed:?}");
    let done = lab.wait(&id, "done");
    assert_eq!(done["result"], "有权限了");
    lab.wait(&after, "done");

    // 宿主记录了 turn reply 时优先把最后一句话写进阻塞原因。
    let id2 = lab.send("silent_reply", &[]);
    let after2 = lab.send("mail", &["--after", &id2]);
    let paused2 = lab.wait(&id2, "blocked");
    assert!(
        paused2["result"]
            .as_str()
            .is_some_and(|r| r.contains("最后一句：缺权限没法继续")),
        "{paused2}"
    );
    assert_eq!(lab.show(&after2)["state"], "waiting");
}

#[test]
fn normal_exit_without_result_blocks_even_with_unlanded_files() {
    let lab = Lab::new("dirty-no-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("dirty_no_result", &[]);
    let card = lab.wait(&id, "blocked");
    assert!(
        card["result"].as_str().unwrap().contains("无法再做"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 1);
    assert!(
        Path::new(card["dir"].as_str().unwrap())
            .join("left.txt")
            .exists()
    );
}

#[test]
fn a_written_result_is_not_asked_for_again_when_only_landing_is_left() {
    let lab = Lab::new("kept-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("stale_result", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "第一轮", "{card}");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let prompt = requests[1]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("只差收尾") && !prompt.contains("还没完"),
        "{prompt}"
    );
    assert_eq!(
        lab.repo
            .git(&lab.repo.repo, &["show", "refs/aigit/main:left.txt"]),
        "mine"
    );
}

#[test]
fn a_result_for_an_older_plan_is_not_accepted() {
    let lab = Lab::new("stale-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("edited_result", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let card = lab.wait(&id, "blocked");
    assert!(
        card["result"].as_str().unwrap().contains("第二轮未写结果"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 2);
    assert_eq!(card["execution_results"][0]["result"], "旧计划的结果");
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(
        lab.repo
            .git(&lab.repo.repo, &["show", "refs/aigit/main:left.txt"]),
        "mine"
    );
}
