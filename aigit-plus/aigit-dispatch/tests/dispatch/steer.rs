use super::*;
use crate::peer::{peer, sync};

fn busy(lab: &Lab) -> (String, String) {
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("interrupt", &[]);
    let session = wait_for_ok("正在长等待", || {
        let pid = fs::read_to_string(lab.host.with_extension("up")).unwrap_or_default();
        pid.trim().parse::<u32>().map(|pid| format!("s{pid}"))
    });
    (id, session)
}

#[test]
fn busy_worker_stops_before_the_same_session_gets_the_text() {
    for route in ["say", "steer", "message"] {
        let lab = Lab::new(route);
        let (id, session) = busy(&lab);
        let before = lab.show(&id);
        let agent = format!("demo/{session}");
        let text = "先看这一句\n还有第二行";
        let message = [
            "follow-up",
            "--agent",
            &agent,
            "--key",
            "remote:1",
            "--text",
            text,
            "--steer",
        ];
        let result = match route {
            "say" => lab.card(&["say", &id, "--text", text]),
            "steer" => lab.repo.aigit_raw(
                &lab.repo.repo,
                &[
                    "card",
                    "follow-up",
                    "--agent",
                    &agent,
                    "--steer",
                    "--text",
                    text,
                ],
                &[],
                None,
            ),
            _ => lab.card(&message),
        };
        assert_eq!(result.code, 0, "{result:?}");
        let after = lab.wait(&id, "done");
        assert_eq!(after["agent"], agent);
        assert_eq!(before["dir"], after["dir"]);
        assert_eq!(after["result"], "收到");
        assert_eq!(lab.repo.on_main("kept.txt"), session);
        if route == "message" {
            assert_eq!(lab.card(&message).json["card"], id);
        }
        let requests = lab.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[1]["session"], session);
        assert_eq!(
            requests[1]["prompt"]
                .as_str()
                .unwrap()
                .matches(text)
                .count(),
            1
        );
    }
}

#[test]
fn remote_conversation_interrupts_a_running_dispatch_once() {
    for route in ["say", "reply"] {
        let lab = Lab::new(route);
        let remote = peer(&lab.repo);
        let message = build_bin(Path::new(dispatch_bin()), "aigit-message", "aigit-message");
        for repo in [&lab.repo, &remote] {
            repo.link_bin(&message, "aigit-message");
            repo.aigit(&repo.repo, &["message", "setup"]);
        }
        let (id, session) = busy(&lab);
        let original = lab.show(&id);
        let agent = format!("demo/{session}");
        let sent = if route == "reply" {
            let question = lab.repo.aigit(
                &lab.repo.repo,
                &[
                    "message",
                    "send",
                    "target",
                    "下一步？",
                    "--from-agent",
                    &agent,
                    "--to-agent",
                    "demo/boss",
                ],
            );
            Some(question["message"]["id"].as_str().unwrap().to_owned())
        } else {
            None
        };
        // 这家测试宿主只报请求开头。主动刷新卡片，发布刚刚认上的会话号。
        let refresh = lab.repo.aigit_raw(
            &lab.repo.repo,
            &["card", "multi-facts"],
            &[],
            Some(br#"{"protocol":1,"op":"refresh"}"#),
        );
        assert_eq!(refresh.code, 0, "{refresh:?}");
        sync(&lab.repo);
        sync(&remote);
        let text = "跨机插话，先看这一句";
        let message = if let Some(question) = sent {
            remote.aigit(&remote.repo, &["message", "reply", &question, text])
        } else {
            remote.aigit(&remote.repo, &["card", "say", &id, "--text", text])["delivery"].clone()
        };
        sync(&remote);
        sync(&lab.repo);
        let after = lab.wait(&id, "done");
        assert_eq!(after["result"], "收到");
        assert_eq!(after["dir"], original["dir"]);
        assert_eq!(after["agent"], agent);
        assert_eq!(lab.repo.on_main("kept.txt"), session);
        sync(&lab.repo);
        let inbox = lab
            .repo
            .aigit(&lab.repo.repo, &["message", "inbox", "--agent", &agent]);
        let delivery = &inbox["deliveries"][0];
        assert_eq!(delivery["id"], message["message"]["id"], "{inbox}");
        let outcome = &delivery["attempts"][0]["outcome"];
        assert_eq!(outcome["status"], "dispatched", "{inbox}");
        assert_eq!(outcome["card"], id);
        let requests = lab.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[1]["session"], session);
        assert_eq!(
            requests[1]["prompt"]
                .as_str()
                .unwrap()
                .matches(text)
                .count(),
            1
        );
    }
}
