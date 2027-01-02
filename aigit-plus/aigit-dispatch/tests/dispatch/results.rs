/// 发卡的会话不用守着：能随时看做到哪了，有结果时会被告诉。人发的卡不告诉谁。
#[test]
fn a_failed_result_notification_is_retried_after_the_card_is_closed() {
    let lab = Lab::new("result-retry");
    lab.sender();
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let agent = lab.repo.bin_dir.join("aigit-agent");
    let real = lab.repo.bin_dir.join("real-agent");
    fs::rename(&agent, &real).unwrap();
    lab.repo.write_exec(
        &agent,
        r#"#!/bin/sh
if test "$1" = say; then
    touch "$0.failed"
    exit 1
fi
exec "$(dirname "$0")/real-agent" "$@"
"#,
    );
    let id = lab.send("breaks", &[]);
    lab.wait(&id, "failed");
    wait_for("首次投递失败", || {
        agent.with_extension("failed").is_file()
    });
    fs::rename(real, agent).unwrap();
    lab.card(&["_tick"]);
    lab.card(&["_tick"]);
    let status = lab.repo.aigit(
        &lab.repo.repo,
        &["agent", "messages", "--to", "codex/boss", "--json"],
    );
    let notes = status["messages"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "{status}");
    assert_eq!(notes[0]["key"], format!("card-{id}"));
}

#[test]
fn the_sender_can_look_in_and_is_told_the_result() {
    let lab = Lab::new("callback");
    lab.sender();
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let told = || {
        let status = lab.repo.aigit(
            &lab.repo.repo,
            &["agent", "messages", "--to", "codex/boss", "--json"],
        );
        status["messages"].as_array().unwrap().clone()
    };
    let id = lab.send("breaks", &["--by", "web"]);
    lab.wait(&id, "failed");
    let id = lab.send("breaks", &[]);
    lab.wait(&id, "failed");
    let watched = lab.send("slow", &[]);
    wait_for("agent 在干活", || {
        Path::new(&format!("{}.up", lab.host.display())).exists()
    });
    let shown = lab.card(&["show", &watched, "--recent", "3"]);
    assert_eq!(shown.json["card"]["recent"][0]["text"], "在看", "{shown:?}");
    wait_for("前一张的结果送到，没做完的不说", || {
        told().len() == 1
    });
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    lab.wait(&watched, "done");
    let mut notes = vec![];
    wait_for("两张卡的结果都送到", || {
        notes = told();
        notes.len() >= 2
    });
    assert_eq!(notes.len(), 2, "{notes:?}");
    let note = notes
        .iter()
        .find(|n| n["key"] == format!("card-{id}"))
        .unwrap();
    assert_eq!(
        (&note["to"], &note["need"]),
        (&json!("codex/boss"), &json!("act"))
    );
    assert!(
        note["text"].as_str().unwrap().contains("没有额度了"),
        "{note}"
    );

    // 主动取走已经做完的那张，另一张的暂停提醒仍要送。
    let read = lab.card(&["show", &watched, "--ack"]);
    assert_eq!(read.json["card"]["result"], "做完了", "{read:?}");
    assert_eq!(read.json["acknowledged"], true, "{read:?}");
    let remaining = told();
    assert_eq!(remaining.len(), 1, "{remaining:?}");
    assert_eq!(remaining[0]["key"], format!("card-{id}"));
}

/// 派出去的 agent 自己又发了卡就退出。那张卡有结果时，它的会话接着做，不用谁守着。
#[test]
fn a_dispatched_sender_is_brought_back_when_its_own_card_ends() {
    let lab = Lab::new("leads");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("leads", &[]);
    let agent = lab.done_with_agent(&first)["agent"].clone();
    let cards = || {
        lab.card(&["ls", "--all"]).json["cards"]
            .as_array()
            .unwrap()
            .clone()
    };
    let child = cards()
        .into_iter()
        .find(|c| c["goal"] == "分出去的")
        .unwrap();
    let child = child["id"].as_str().unwrap().to_owned();
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    lab.wait(&child, "done");
    let again = || {
        let of = |c: &Value| c["agent"] == agent && c["id"] != first.as_str();
        cards().into_iter().filter(of).collect::<Vec<_>>()
    };
    wait_for("发卡的会话接着做完", || {
        again()
            .first()
            .is_some_and(|c| c["state"] == "closed" && c["reason"] == "done")
    });
    for _ in 0..3 {
        let resumed = lab.card(&["_tick"]);
        assert_eq!(resumed.code, 0, "{resumed:?}");
        lab.repo.aigit(&lab.repo.repo, &["agent", "_tick"]);
        let recent = lab.card(&["show", &first, "--recent", "3"]);
        assert_eq!(
            recent.json["card"]["recent"][0]["text"], "在看",
            "{recent:?}"
        );
    }
    assert_eq!(cards().len(), 3, "{:?}", cards());
    assert_eq!(lab.requests().len(), 3, "{:?}", lab.requests());
    let again = again();
    assert_eq!(again.len(), 1, "{again:?}");
    let shown = lab.show(again[0]["id"].as_str().unwrap());
    assert_eq!(shown["result"], "第二轮", "{shown}");
    assert!(shown["goal"].as_str().unwrap().contains(&child), "{shown}");
}
