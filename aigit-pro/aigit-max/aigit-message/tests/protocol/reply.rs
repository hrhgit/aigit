use super::*;

const SENDER: &str = "0123456789abcdef0123456789abcdef";

fn reply(repo: &TestRepo, id: &str) -> RunOut {
    repo.exec(
        message_bin(),
        &repo.repo,
        &["reply", id, "装好了", "--json"],
        &[("AIGIT_AGENT", "codex/me")],
        None,
    )
}

#[test]
fn reply_takes_the_address_from_the_received_message() {
    let repo = TestRepo::new("aigit-message", "reply", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let info = repo.exec(
        &repo.aigit,
        &repo.repo,
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(br#"{"protocol":2,"op":"main","on_disk":true}"#),
    );
    let me = info.json["machine"].as_str().unwrap().to_owned();

    // 依次是：带会话、只有类型、没有发件人、发给别的机器。
    let mut state = json!({"format":1,"clock":4,"messages":{}});
    for (clock, from, to) in [
        (1, json!("claude/s1"), me.as_str()),
        (2, json!("claude"), me.as_str()),
        (3, Value::Null, me.as_str()),
        (4, json!("claude/s1"), "other"),
    ] {
        let id = format!("{SENDER}:{clock}");
        let mut message = json!({"id":id,"clock":clock,"from_machine":SENDER,"to_machine":to,
            "to_agent":"codex","to_session":"me","body":"请装上新版"});
        if !from.is_null() {
            message["from_agent"] = from;
        }
        state["messages"][&id] = message;
    }
    assert_eq!(receive(&repo, &[(SENDER, state)]).code, 0);

    let before = saved(&repo);
    for (clock, error) in [
        (2, "no_reply_address"),
        (3, "no_reply_address"),
        (4, "not_received"),
        (9, "message_not_found"),
    ] {
        let out = reply(&repo, &format!("{SENDER}:{clock}"));
        assert_ne!(out.code, 0, "{out:?}");
        assert_eq!(out.json["error"], error, "{out:?}");
    }
    assert_eq!(saved(&repo), before, "没有地址时不能留下消息");

    let out = reply(&repo, &format!("{SENDER}:1"));
    assert_eq!(out.code, 0, "{out:?}");
    let sent = &out.json["message"];
    assert_eq!(sent["from_machine"], me);
    assert_eq!(sent["from_agent"], "codex/me");
    assert_eq!(sent["to_machine"], SENDER);
    assert_eq!(sent["body"], "装好了");
    let (agent, session) = (sent["to_agent"].as_str(), sent["to_session"].as_str());
    assert!(
        (agent, session) == (Some("claude"), Some("s1")) || agent == Some("claude/s1"),
        "{sent}"
    );
}

#[test]
#[cfg(unix)]
fn delivered_text_carries_the_reply_command_only_with_a_sender_session() {
    let repo = TestRepo::new("aigit-message", "reply-hint", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo.config("aigit-card.ready.dispatch", "v1");
    repo.write_exec(
        repo.bin_dir.join("aigit-card"),
        "#!/bin/sh\necho \"$7\" >> calls\necho '{\"ok\":true,\"card\":\"a1b2c3d4\"}'\n",
    );
    for (sender, from) in [("a", "claude/s1"), ("c", "claude")] {
        let mut state = mail(sender);
        let message = &mut state["messages"][format!("{sender}:1")];
        message["to_agent"] = json!("demo");
        message["to_session"] = json!("@new:v1");
        message["from_agent"] = json!(from);
        let out = receive(&repo, &[(sender, state)]);
        assert_eq!(out.code, 0, "{out:?}");
    }
    let calls = repo.read(&repo.repo, "calls");
    assert!(calls.contains("aigit message reply a:1 "), "{calls}");
    assert!(!calls.contains("aigit message reply c:1"), "{calls}");
}
